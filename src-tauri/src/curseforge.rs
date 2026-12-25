use crate::models::{InstalledContent, Instance};
use crate::state::AppState;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

const GAME_ID: u32 = 432; // Minecraft

pub const CF_OFFICIAL_BASE: &str = "https://api.curseforge.com/v1";
pub const CF_MCIM_BASE: &str = "https://mod.mcimirror.top/curseforge/v1";
const SERVER_KEY_PATH: &str = "/api/v1/config/curseforge-key";
const CACHE_FILE_NAME: &str = "qookix_cf_key.txt";
/// 防止 401/403/429 时反复打服务端（服务端限流 10 次/分钟）。
const REFRESH_COOLDOWN: Duration = Duration::from_secs(10);
/// 服务端下发 Key 请求超时。
const SERVER_KEY_TIMEOUT: Duration = Duration::from_secs(12);
/// 官方 API 探测超时（避免长超时把界面卡死）。
const OFFICIAL_TIMEOUT: Duration = Duration::from_secs(8);
/// MCIM 镜像请求超时（搜索结果未开 gzip 时体积较大，弱网下需要更宽裕的超时）。
const MCIM_TIMEOUT: Duration = Duration::from_secs(30);

/// CurseForge class ids for Minecraft content.
pub fn class_id_for(kind: &str) -> u32 {
    match kind {
        "modpack" => 4471,
        "resourcepack" => 12,
        "shader" => 6552,
        "datapack" => 6945,
        _ => 6, // mods
    }
}

/// Built-in CurseForge API Key. Injected at compile time via CURSEFORGE_API_KEY env var.
pub const BUILTIN_CF_API_KEY: &str = match option_env!("CURSEFORGE_API_KEY") {
    Some(k) => k,
    None => "",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    User,
    Builtin,
    Server,
}

impl KeySource {
    pub fn is_server(self) -> bool {
        self == KeySource::Server
    }
}

struct KeyState {
    cached_server_key: Option<String>,
    cache_loaded_for: Option<PathBuf>,
    last_refresh_attempt: Option<Instant>,
    app: Option<tauri::AppHandle>,
}

fn key_state() -> &'static Mutex<KeyState> {
    static STATE: OnceLock<Mutex<KeyState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(KeyState {
            cached_server_key: None,
            cache_loaded_for: None,
            last_refresh_attempt: None,
            app: None,
        })
    })
}

fn lock_state() -> std::sync::MutexGuard<'static, KeyState> {
    key_state().lock().unwrap_or_else(|e| e.into_inner())
}

/// 注册全局 AppHandle，用于发送 `browse://status` 事件及在登录生命周期触发服务端 Key 同步。
pub fn set_app_handle(app: tauri::AppHandle) {
    lock_state().app = Some(app);
}

fn emit_status(msg: &str) {
    let app = lock_state().app.clone();
    if let Some(app) = app {
        let _ = app.emit("browse://status", json!({ "message": msg }));
    }
}

fn cache_path(root: &Path) -> PathBuf {
    root.join(CACHE_FILE_NAME)
}

fn read_cache_file(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_cache_file(path: &Path, key: &str) {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, trimmed);
}

fn load_cached_key(root: &Path) -> Option<String> {
    let path = cache_path(root);
    {
        let g = lock_state();
        if g.cache_loaded_for.as_deref() == Some(path.as_path()) {
            return g.cached_server_key.clone();
        }
    }
    let from_disk = read_cache_file(&path);
    let mut g = lock_state();
    if g.cache_loaded_for.as_deref() != Some(path.as_path()) {
        g.cached_server_key = from_disk;
        g.cache_loaded_for = Some(path);
    }
    g.cached_server_key.clone()
}

fn save_cached_key(root: &Path, key: &str) {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return;
    }
    let path = cache_path(root);
    {
        let mut g = lock_state();
        g.cached_server_key = Some(trimmed.to_string());
        g.cache_loaded_for = Some(path.clone());
    }
    write_cache_file(&path, trimmed);
}

pub fn parse_server_key(val: &Value) -> Option<String> {
    val.get("apiKey")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn should_fetch_server_key(force_fetch: bool, cached: Option<&str>) -> bool {
    force_fetch || cached.is_none()
}

pub fn should_refresh_on_status(is_server_key: bool, status: u16) -> bool {
    is_server_key && (status == 401 || status == 403)
}

pub fn resolve_key_from(
    user_key: Option<&str>,
    builtin_key: &str,
    cached_server_key: Option<&str>,
) -> Option<(String, KeySource)> {
    if let Some(k) = user_key.map(str::trim).filter(|s| !s.is_empty()) {
        return Some((k.to_string(), KeySource::User));
    }
    let builtin = builtin_key.trim();
    if !builtin.is_empty() {
        return Some((builtin.to_string(), KeySource::Builtin));
    }
    cached_server_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|k| (k.to_string(), KeySource::Server))
}

/// 解析优先级：
/// 1. 用户自填 `settings.curseforge_api_key`（不走自动轮换）
/// 2. 编译期 `BUILTIN_CF_API_KEY`（不走自动轮换）
/// 3. 服务端下发并本地缓存的 Key（遇 401/403 带冷却自动轮换）
/// 4. `None`（直接走 MCIM 免 Key 兜底）
pub fn resolve_key(state: &AppState) -> Option<(String, KeySource)> {
    let user_key = state.settings().curseforge_api_key.clone();
    let cached = load_cached_key(&state.root);
    resolve_key_from(user_key.as_deref(), BUILTIN_CF_API_KEY, cached.as_deref())
}

pub fn fallback_mirror_base_from(configured_api: &str) -> String {
    let trimmed = configured_api.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == CF_OFFICIAL_BASE {
        CF_MCIM_BASE.to_string()
    } else {
        trimmed.to_string()
    }
}

fn fallback_mirror_base(state: &AppState) -> String {
    fallback_mirror_base_from(&crate::mirror::content_api(state, "curseforge"))
}

pub fn build_batch_file_ids_payload(file_id: &str) -> Result<Value, String> {
    let id_num: u64 = file_id
        .trim()
        .parse()
        .map_err(|_| format!("无效的 CurseForge fileId: {file_id}"))?;
    Ok(json!({ "fileIds": [id_num] }))
}

pub fn wrap_single_file_from_batch(val: &Value, file_id: &str) -> Result<Value, String> {
    let first = val
        .get("data")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .cloned()
        .ok_or_else(|| format!("CurseForge 镜像未找到文件 {file_id}"))?;
    Ok(json!({ "data": first }))
}

/// 在后台触发一次服务端 CF Key 同步（供登录 / 2FA 登录成功后调用，不阻塞主命令）。
pub fn spawn_server_key_sync(force_fetch: bool) {
    let Some(app) = lock_state().app.clone() else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let _ = sync_server_key(&state, force_fetch).await;
    });
}

/// 同步服务端下发的 CurseForge Key（复用桌面端 `qookix` 会话与刷新机制）。
/// - `force_fetch = true`（登录/2FA 登录）：强制拉取一次并在 200 且含有效 `apiKey` 时更新缓存。
/// - `force_fetch = false`（启动恢复会话）：仅在本地尚无缓存 Key 时拉取（省配额）。
/// - 未登录、401/403/429/503、网络错误或超时：绝不覆盖本地已有缓存。
pub async fn sync_server_key(state: &AppState, force_fetch: bool) -> bool {
    let cached = load_cached_key(&state.root);
    if !should_fetch_server_key(force_fetch, cached.as_deref()) {
        return true;
    }
    let Some(token) = crate::qookix::api::optional_access_token(state).await else {
        return false;
    };
    fetch_server_key_with_token(state, &token).await.is_some()
}

/// 使用指定 Bearer token 从服务端拉取 CurseForge Key（裸 JSON 响应）。
/// 仅在 200 且拿到非空 `apiKey` 时更新本地缓存；其余状态一律保留原缓存。
async fn fetch_server_key_with_token(state: &AppState, token: &str) -> Option<String> {
    let url = format!("{}{}", crate::qookix::api::BASE, SERVER_KEY_PATH);
    let resp = state
        .client
        .get(&url)
        .timeout(SERVER_KEY_TIMEOUT)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await;

    match resp {
        Ok(r) => {
            let status = r.status();
            if status.is_success() {
                if let Ok(val) = r.json::<Value>().await {
                    if let Some(key) = parse_server_key(&val) {
                        save_cached_key(&state.root, &key);
                        crate::util::log_line("[curseforge] 已从服务端更新 CF Key 缓存");
                        return Some(key);
                    }
                }
                crate::util::log_line("[curseforge] 服务端 CF Key 响应缺少 apiKey");
            } else {
                crate::util::log_line(&format!(
                    "[curseforge] 拉取服务端 CF Key 失败: HTTP {status}"
                ));
            }
            None
        }
        Err(e) => {
            crate::util::log_line(&format!("[curseforge] 拉取服务端 CF Key 失败: {e}"));
            None
        }
    }
}

/// 若当前已登录且超过冷却时间，重新拉取一把服务端 Key（用于 CF 返回 401/403 后轮换）。
async fn refresh_server_key(state: &AppState) -> Option<String> {
    {
        let mut g = lock_state();
        if let Some(last) = g.last_refresh_attempt {
            if last.elapsed() < REFRESH_COOLDOWN {
                return None;
            }
        }
        g.last_refresh_attempt = Some(Instant::now());
    }
    let token = crate::qookix::api::optional_access_token(state).await?;
    fetch_server_key_with_token(state, &token).await
}

/// reqwest 的 Display 只给最外层（"error sending request for url (...)"），
/// 真正原因（DNS 解析失败 / TCP 连不上 / TLS 握手失败 / 连接被重置）都挂在
/// source 链上。逐层拼出来，否则排查时只能看到一句无信息量的"发送失败"。
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(err) = cur {
        let msg = err.to_string();
        if !msg.is_empty() && !out.contains(&msg) {
            out.push_str(" <- ");
            out.push_str(&msg);
        }
        cur = err.source();
    }
    out
}

async fn try_official_get(
    state: &AppState,
    url: &str,
    key: &str,
) -> Option<(u16, Option<Value>)> {
    let resp = state
        .client
        .get(url)
        .timeout(OFFICIAL_TIMEOUT)
        .header("x-api-key", key)
        .send()
        .await
        .ok()?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Some((status, None));
    }
    let json = resp.json::<Value>().await.ok();
    Some((status, json))
}

async fn try_official_post(
    state: &AppState,
    url: &str,
    key: &str,
    payload: &Value,
) -> Option<(u16, Option<Value>)> {
    let resp = state
        .client
        .post(url)
        .timeout(OFFICIAL_TIMEOUT)
        .header("x-api-key", key)
        .json(payload)
        .send()
        .await
        .ok()?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Some((status, None));
    }
    let json = resp.json::<Value>().await.ok();
    Some((status, json))
}

async fn mcim_get_json(state: &AppState, url: &str) -> Result<Value, String> {
    let resp = state
        .client
        .get(url)
        .timeout(MCIM_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("CurseForge 镜像请求失败: {}", error_chain(&e)))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取 CurseForge 镜像响应失败: {e}"))?;
    if !status.is_success() {
        return Err(format!("CurseForge 镜像返回状态 HTTP {status}"));
    }
    serde_json::from_str(&text).map_err(|e| {
        let snippet = text.chars().take(200).collect::<String>();
        format!("CurseForge 镜像响应解析失败 (HTTP {status}): {e}\n响应内容: {snippet}")
    })
}

async fn mcim_post_json(state: &AppState, url: &str, payload: &Value) -> Result<Value, String> {
    let resp = state
        .client
        .post(url)
        .timeout(MCIM_TIMEOUT)
        .json(payload)
        .send()
        .await
        .map_err(|e| format!("CurseForge 镜像请求失败: {}", error_chain(&e)))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取 CurseForge 镜像响应失败: {e}"))?;
    if !status.is_success() {
        return Err(format!("CurseForge 镜像返回状态 HTTP {status}"));
    }
    serde_json::from_str(&text).map_err(|e| {
        let snippet = text.chars().take(200).collect::<String>();
        format!("CurseForge 镜像响应解析失败 (HTTP {status}): {e}\n响应内容: {snippet}")
    })
}

/// 向 CurseForge 发起 GET 请求：
/// 有 Key 时优先直连官方（8s 超时；服务端 Key 遇 401/403 带 10s 冷却重拉并重试一次），
/// 无 Key 或官方不可用时自动回退到 MCIM 免 Key 镜像（30s 超时，不带无效 x-api-key）。
async fn get(state: &AppState, path: &str, params: &[(&str, String)]) -> Result<Value, String> {
    let query = params
        .iter()
        .map(|(k, v)| format!("{k}={}", crate::modrinth::urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let pq = if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    };
    let official_url = format!("{CF_OFFICIAL_BASE}{pq}");
    let mirror_url = format!("{}{pq}", fallback_mirror_base(state));

    if let Some((key, source)) = resolve_key(state) {
        emit_status("正在连接 CurseForge 官方 API…");
        if let Some((status, val)) = try_official_get(state, &official_url, &key).await {
            if let Some(json) = val {
                return Ok(json);
            }
            if should_refresh_on_status(source.is_server(), status) {
                emit_status("官方返回鉴权失败，正在尝试获取新 Key…");
                if let Some(new_key) = refresh_server_key(state).await {
                    if new_key != key {
                        emit_status("已换取新 Key，正在重试 CurseForge 官方 API…");
                        if let Some((_, Some(json))) =
                            try_official_get(state, &official_url, &new_key).await
                        {
                            return Ok(json);
                        }
                    }
                }
            }
        }
        emit_status("官方 API 不可用，正在切换到 MCIM 镜像…");
        crate::util::log_line(&format!("[curseforge] 官方 API 不可用，回退镜像: {pq}"));
    } else {
        emit_status("未配置 API Key，正在通过 MCIM 镜像加载…");
    }

    mcim_get_json(state, &mirror_url).await
}

/// 获取单个文件信息：
/// 官方支持 `GET /v1/mods/files/{id}`（或 `/mods/{pid}/files/{fid}`），但 MCIM 该路径返回 404，
/// 回退时改用 MCIM 已验证可用的批量接口 `POST /v1/mods/files` 并取 `data[0]` 包回 `{ "data": first }`。
async fn cf_get_file_json(state: &AppState, file_id: &str) -> Result<Value, String> {
    let official_url = format!("{CF_OFFICIAL_BASE}/mods/files/{file_id}");
    let mirror_url = format!("{}/mods/files", fallback_mirror_base(state));

    if let Some((key, source)) = resolve_key(state) {
        emit_status("正在获取 CurseForge 文件信息…");
        if let Some((status, val)) = try_official_get(state, &official_url, &key).await {
            if let Some(json) = val {
                return Ok(json);
            }
            if should_refresh_on_status(source.is_server(), status) {
                emit_status("官方返回鉴权失败，正在尝试获取新 Key…");
                if let Some(new_key) = refresh_server_key(state).await {
                    if new_key != key {
                        emit_status("已换取新 Key，正在重试官方 API…");
                        if let Some((_, Some(json))) =
                            try_official_get(state, &official_url, &new_key).await
                        {
                            return Ok(json);
                        }
                    }
                }
            }
        }
        emit_status("官方 API 不可用，正在通过 MCIM 镜像获取文件信息…");
    } else {
        emit_status("正在通过 MCIM 镜像获取文件信息…");
    }

    let payload = build_batch_file_ids_payload(file_id)?;
    let val = mcim_post_json(state, &mirror_url, &payload).await?;
    wrap_single_file_from_batch(&val, file_id)
}

/// 批量获取模组信息（`POST /mods`）：同样遵守官方优先 + 服务端 Key 自动轮换 + MCIM 免 Key 回退。
async fn cf_post_mods_batch(state: &AppState, mod_ids: &[u64]) -> Result<Value, String> {
    let payload = json!({ "modIds": mod_ids });
    let official_url = format!("{CF_OFFICIAL_BASE}/mods");
    let mirror_url = format!("{}/mods", fallback_mirror_base(state));

    if let Some((key, source)) = resolve_key(state) {
        if let Some((status, val)) = try_official_post(state, &official_url, &key, &payload).await {
            if let Some(json) = val {
                return Ok(json);
            }
            if should_refresh_on_status(source.is_server(), status) {
                if let Some(new_key) = refresh_server_key(state).await {
                    if new_key != key {
                        if let Some((_, Some(json))) =
                            try_official_post(state, &official_url, &new_key, &payload).await
                        {
                            return Ok(json);
                        }
                    }
                }
            }
        }
    }

    mcim_post_json(state, &mirror_url, &payload).await
}

/// Fetch a single mod file's metadata (fileName, fileLength, downloadUrl) by project + file id.
pub async fn file_info(state: &AppState, _project_id: u64, file_id: u64) -> Result<Value, String> {
    cf_get_file_json(state, &file_id.to_string()).await
}

/// CurseForge relationType → dependency type string matching Modrinth format.
fn relation_type(rt: u64) -> &'static str {
    match rt {
        1 => "embedded",
        2 => "optional",
        3 => "required",
        5 => "incompatible",
        6 => "embedded",
        _ => "required",
    }
}

/// Dependencies of a CurseForge file: fetch file → extract dependencies → batch-fetch mod info.
pub async fn dependencies(state: &AppState, _mod_id: &str, file_id: &str) -> Result<Vec<Value>, String> {
    let body = cf_get_file_json(state, file_id).await?;
    let file = body.get("data").unwrap_or(&body);
    let deps = file.get("dependencies").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    if deps.is_empty() {
        return Ok(vec![]);
    }
    // Collect mod IDs for batch lookup
    let mod_ids: Vec<u64> = deps
        .iter()
        .filter_map(|d| d.get("modId").and_then(|v| v.as_u64()))
        .collect();
    // Batch fetch mod info via POST /mods (with official -> MCIM fallback & timeouts)
    let mut info_map: std::collections::HashMap<u64, (String, String)> = std::collections::HashMap::new();
    if !mod_ids.is_empty() {
        if let Ok(body) = cf_post_mods_batch(state, &mod_ids).await {
            if let Some(data) = body.get("data").and_then(|d| d.as_array()) {
                for m in data {
                    if let Some(id) = m.get("id").and_then(|v| v.as_u64()) {
                        let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let slug = m.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        info_map.insert(id, (name, slug));
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for dep in &deps {
        let Some(mod_id) = dep.get("modId").and_then(|v| v.as_u64()) else { continue };
        let rt = dep.get("relationType").and_then(|v| v.as_u64()).unwrap_or(3);
        let (title, slug) = info_map.get(&mod_id).cloned().unwrap_or_default();
        let vid = dep
            .get("fileId")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string())
            .unwrap_or_default();
        out.push(json!({
            "projectId": mod_id.to_string(),
            "title": title,
            "slug": slug,
            "dependencyType": relation_type(rt),
            "versionId": vid,
        }));
    }
    Ok(out)
}

/// Search CurseForge mods/modpacks/resourcepacks/shaders.
pub async fn search(
    state: &AppState,
    query: &str,
    kind: &str,
    category_id: u32,
    page: usize,
    page_size: usize,
    game_version: &str,
    loader: &str,
    sort: &str,
) -> Result<Value, String> {
    let page_size = page_size.max(1);
    let index = page * page_size;
    // CurseForge API rejects index > 10000 with HTTP 400
    if index > 10000 {
        return Ok(json!({ "hits": [], "total": 0 }));
    }
    let class_id = class_id_for(kind);
    // CurseForge sortField: 2 = popularity, 3 = recently updated, 6 = total downloads
    let sort_field = match sort {
        "newest" | "updated" => "3",
        "downloads" => "6",
        _ => "2",
    };
    let mut params: Vec<(&str, String)> = vec![
        ("gameId", GAME_ID.to_string()),
        ("classId", class_id.to_string()),
        ("pageSize", page_size.to_string()),
        ("index", index.to_string()),
        ("sortField", sort_field.to_string()),
        ("sortOrder", "desc".to_string()),
    ];
    if !query.trim().is_empty() {
        params.push(("searchFilter", query.trim().to_string()));
    }
    if category_id > 0 {
        params.push(("categoryId", category_id.to_string()));
    }
    if !game_version.is_empty() {
        params.push(("gameVersion", game_version.to_string()));
    }
    let loader_id = match loader {
        "forge" => Some(1),
        "fabric" => Some(4),
        "quilt" => Some(5),
        "neoforge" => Some(6),
        _ => None,
    };
    if let Some(id) = loader_id {
        params.push(("modLoaderType", id.to_string()));
    }
    let body = get(state, "/mods/search", &params).await?;
    let data = body.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let out: Vec<Value> = data
        .iter()
        .map(|m| {
            let logo = m.get("logo").and_then(|l| l.get("url")).and_then(|v| v.as_str()).unwrap_or("");
            let featured = m.get("screenshots")
                .and_then(|s| s.as_array())
                .and_then(|s| s.first())
                .and_then(|x| x.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            json!({
                "provider": "curseforge",
                "id": m.get("id").and_then(|v| v.as_u64()).unwrap_or(0).to_string(),
                "slug": m.get("slug").and_then(|v| v.as_str()).unwrap_or(""),
                "title": m.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                "description": m.get("summary").and_then(|v| v.as_str()).unwrap_or(""),
                "author": m.get("authors").and_then(|a| a.as_array()).and_then(|a| a.first()).and_then(|x| x.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
                "downloads": m.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0),
                "follows": 0,
                "icon_url": logo,
                "project_type": kind,
                "categories": m.get("categories").and_then(|c| c.as_array()).map(|c| c.iter().filter_map(|x| x.get("name").and_then(|v| v.as_str()).map(|s| s.to_string())).collect::<Vec<_>>()).unwrap_or_default(),
                "latest_version": "",
                "game_versions": m.get("gameVersions").and_then(|v| v.as_array()).cloned().unwrap_or_default(),
                "updated": m.get("dateModified").and_then(|v| v.as_str()).unwrap_or(""),
                "featured_image": featured,
                "_sort_ts": m.get("dateModified").and_then(|v| v.as_str()).unwrap_or(""),
            })
        })
        .collect();
    let total = body.get("pagination").and_then(|p| p.get("totalCount")).and_then(|v| v.as_u64()).unwrap_or(0);
    Ok(json!({ "hits": out, "total": total }))
}

/// Categories for a content class (for the filter dropdown).
pub async fn categories(state: &AppState, kind: &str) -> Result<Vec<Value>, String> {
    let body = get(state, "/categories", &[("gameId", GAME_ID.to_string())]).await?;
    let class_id = class_id_for(kind);
    let data = body.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    Ok(data
        .iter()
        .filter(|c| c.get("classId").and_then(|v| v.as_u64()).unwrap_or(0) == class_id as u64)
        .map(|c| {
            json!({
                "id": c.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                "name": c.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            })
        })
        .collect())
}

/// Fetch a single CurseForge mod's full info (used when opening a dependency).
/// 拉取 CurseForge 项目完整正文（HTML），用于详情展示。
pub async fn project_description(state: &AppState, mod_id: &str) -> Result<String, String> {
    let body = get(state, &format!("/mods/{mod_id}/description"), &[]).await?;
    Ok(body
        .get("data")
        .and_then(|d| d.as_str())
        .unwrap_or("")
        .to_string())
}

pub async fn project_info(state: &AppState, mod_id: &str) -> Result<Value, String> {
    let body = get(state, &format!("/mods/{mod_id}"), &[]).await?;
    let m = body.get("data").cloned().unwrap_or(body);
    let logo = m
        .get("logo")
        .and_then(|l| l.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kind = match m.get("classId").and_then(|v| v.as_u64()).unwrap_or(6) {
        4471 => "modpack",
        12 => "resourcepack",
        6552 => "shader",
        6945 => "datapack",
        _ => "mod",
    };
    let mut gv: Vec<String> = m
        .get("gameVersions")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    if gv.is_empty() {
        let mut set = std::collections::HashSet::new();
        if let Some(idx) = m.get("latestFilesIndexes").and_then(|v| v.as_array()) {
            for e in idx {
                if let Some(s) = e.get("gameVersion").and_then(|v| v.as_str()) {
                    set.insert(s.to_string());
                }
            }
        }
        if set.is_empty() {
            if let Some(files) = m.get("latestFiles").and_then(|v| v.as_array()) {
                for f in files {
                    if let Some(arr) = f.get("gameVersions").and_then(|v| v.as_array()) {
                        for g in arr {
                            if let Some(s) = g.as_str() {
                                set.insert(s.to_string());
                            }
                        }
                    }
                }
            }
        }
        gv = set.into_iter().collect();
    }
    // 图库：CurseForge 的 Mod 对象带 screenshots（thumbnailUrl 为缩略图，url 为原图）
    let gallery: Vec<Value> = m
        .get("screenshots")
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let url = s.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let thumb = s.get("thumbnailUrl").and_then(|v| v.as_str()).unwrap_or("");
                    let full = if !url.is_empty() { url } else { thumb };
                    if full.is_empty() {
                        return None;
                    }
                    Some(json!({
                        "url": full,
                        "thumb": if thumb.is_empty() { full } else { thumb },
                        "title": s.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                        "description": s.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                        "featured": false,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "provider": "curseforge",
        "id": m.get("id").and_then(|v| v.as_u64()).unwrap_or(0).to_string(),
        "slug": m.get("slug").and_then(|v| v.as_str()).unwrap_or(""),
        "title": m.get("name").and_then(|v| v.as_str()).unwrap_or(""),
        "description": m.get("summary").and_then(|v| v.as_str()).unwrap_or(""),
        "author": m.get("authors").and_then(|a| a.as_array()).and_then(|a| a.first()).and_then(|x| x.get("name")).and_then(|v| v.as_str()).unwrap_or(""),
        "downloads": m.get("downloadCount").and_then(|v| v.as_u64()).unwrap_or(0),
        "follows": 0,
        "icon_url": logo,
        "project_type": kind,
        "categories": m.get("categories").and_then(|c| c.as_array()).map(|c| c.iter().filter_map(|x| x.get("name").and_then(|v| v.as_str()).map(|s| s.to_string())).collect::<Vec<_>>()).unwrap_or_default(),
        "latest_version": "",
        "game_versions": gv,
        "gallery": gallery,
    }))
}

/// Files of a mod, optionally filtered by game version.
pub async fn files(state: &AppState, mod_id: &str, mc_version: &str, loader: &str, index: u32) -> Result<(Vec<Value>, bool), String> {
    let map_file = |f: &Value| -> Value {
        let rt = f.get("releaseType").and_then(|v| v.as_u64()).unwrap_or(0);
        let vtype = match rt {
            2 => "beta",
            3 => "alpha",
            _ => "release",
        };
        json!({
            "id": f.get("id").and_then(|v| v.as_u64()).unwrap_or(0).to_string(),
            "name": f.get("displayName").and_then(|v| v.as_str()).unwrap_or(""),
            "version_number": f.get("displayName").and_then(|v| v.as_str()).unwrap_or(""),
            "version_type": vtype,
            "date_published": f.get("fileDate").and_then(|v| v.as_str()).unwrap_or(""),
            "release_type": rt,
            "game_versions": f.get("gameVersions").and_then(|v| v.as_array()).cloned().unwrap_or_default(),
            "loaders": []
            // 不返回 filename/size/download_url：安装时后端用文件 id 重新取文件
        })
    };

    let mut params: Vec<(&str, String)> = vec![
        ("pageSize", "100".into()),
        ("index", index.to_string()),
    ];
    if !mc_version.is_empty() {
        params.push(("gameVersion", mc_version.to_string()));
    }
    // CurseForge modLoaderType：1=Forge 3=LiteLoader 4=Fabric 5=Quilt 6=NeoForge
    let ldt = match loader.to_lowercase().as_str() {
        "forge" => 1,
        "liteloader" => 3,
        "fabric" => 4,
        "quilt" => 5,
        "neoforge" => 6,
        _ => 0,
    };
    if ldt > 0 {
        params.push(("modLoaderType", ldt.to_string()));
    }
    let body = get(state, &format!("/mods/{mod_id}/files"), &params).await?;
    let data = body.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let has_more = data.len() >= 100;
    let mapped: Vec<Value> = data.iter().map(map_file).collect();
    Ok((mapped, has_more))
}

/// Check installed CurseForge content for available updates.
///
/// Returns the same shape as `modrinth::check_updates`:
/// `{filename, projectId, currentVersion, latestVersion, latestVersionId, projectTitle, kind}`.
///
/// CurseForge's file list is filtered by game version only; we additionally
/// prefer files whose declared game versions include the instance's loader
/// (case-insensitive) to avoid suggesting cross-loader updates.
pub async fn check_updates(
    state: &AppState,
    instance: &Instance,
    kind: &str,
) -> Result<Vec<Value>, String> {
    let list = crate::instances::list_content(state, &instance.id, kind);
    let loader = instance.loader.as_str().to_lowercase();
    let mut updates = Vec::new();
    for item in list {
        if item.source != "curseforge" {
            continue;
        }
        let (Some(project_id), Some(current_id)) =
            (item.project_id.as_deref(), item.version_id.as_deref())
        else {
            continue;
        };
        let flist = files(state, project_id, &instance.mc_version, "", 0).await?.0;
        if flist.is_empty() {
            continue;
        }
        // Prefer files matching the instance loader, otherwise fall back to all.
        let mut candidates: Vec<&Value> = flist.iter().collect();
        if !loader.is_empty() {
            candidates = candidates
                .iter()
                .cloned()
                .filter(|f| {
                    f.get("game_versions")
                        .and_then(|g| g.as_array())
                        .map(|arr| {
                            arr.iter()
                                .any(|v| v.as_str().map(|s| s.to_lowercase() == loader).unwrap_or(false))
                        })
                        .unwrap_or(false)
                })
                .collect();
        }
        if candidates.is_empty() {
            candidates = flist.iter().collect();
        }
        // Pick the newest file by its publish date.
        let mut newest: Option<&Value> = None;
        for f in &candidates {
            match newest {
                None => newest = Some(f),
                Some(n) => {
                    let nd = n.get("date_published").and_then(|v| v.as_str()).unwrap_or("");
                    let fd = f.get("date_published").and_then(|v| v.as_str()).unwrap_or("");
                    if fd > nd {
                        newest = Some(f);
                    }
                }
            }
        }
        if let Some(latest) = newest {
            let latest_id = latest.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !latest_id.is_empty() && latest_id != current_id {
                let current_version = flist
                    .iter()
                    .find(|f| f.get("id").and_then(|v| v.as_str()).unwrap_or("") == current_id)
                    .and_then(|f| f.get("version_number").and_then(|v| v.as_str()))
                    .unwrap_or(item.version.as_deref().unwrap_or(""))
                    .to_string();
                updates.push(json!({
                    "filename": item.filename,
                    "projectId": project_id,
                    "currentVersion": current_version,
                    "latestVersion": latest.get("version_number").and_then(|v| v.as_str()).unwrap_or(""),
                    "latestVersionId": latest_id,
                    "projectTitle": item.name,
                    "kind": kind,
                    "provider": "curseforge",
                }));
            }
        }
    }
    Ok(updates)
}

/// Download URL for a CurseForge file (edge CDN fallback when downloadUrl is absent).
/// 从 CurseForge `manifest.json` 提取去重后的 (projectID, fileID) 列表。
/// 缺失 id 的条目直接跳过——整合包里偶尔会混入格式不完整的条目。
pub fn manifest_file_pairs(manifest: &Value) -> Vec<(u64, u64)> {
    let files = manifest.get("files").and_then(|f| f.as_array()).cloned().unwrap_or_default();
    let mut seen = std::collections::HashSet::<(u64, u64)>::new();
    let mut out = Vec::new();
    for f in &files {
        let Some(pid) = f.get("projectID").and_then(|v| v.as_u64()) else { continue };
        let Some(fid) = f.get("fileID").and_then(|v| v.as_u64()) else { continue };
        if seen.insert((pid, fid)) {
            out.push((pid, fid));
        }
    }
    out
}

/// 把已取到的文件元数据构造成下载项与内容记录（纯函数，便于单测）。
/// - 只处理 `.jar`（CF 整合包 manifest 里偶尔会有非 jar 条目）
/// - 下载地址走 [`file_download_url`]（downloadUrl 为空时按 fileId 拼 CDN 地址）
pub fn build_manifest_contents(
    metas: &[(u64, u64, Value)],
    mods_dir: &std::path::Path,
) -> (Vec<crate::download::DownloadItem>, Vec<InstalledContent>) {
    let mut items = Vec::new();
    let mut records = Vec::new();
    for (pid, fid, fdata) in metas {
        let fname = fdata.get("fileName").and_then(|v| v.as_str()).unwrap_or("mod.jar").to_string();
        if !fname.ends_with(".jar") || !crate::fsutil::is_safe_filename(&fname) {
            continue;
        }
        let fsize = fdata.get("fileLength").and_then(|v| v.as_u64()).unwrap_or(0);
        // CF 文件元数据自带 SHA-1（algo=1），透传给下载层做完整性校验。
        let sha1 = fdata
            .get("hashes")
            .and_then(|v| v.as_array())
            .and_then(|hashes| {
                hashes.iter().find(|h| h.get("algo").and_then(|a| a.as_u64()) == Some(1))
            })
            .and_then(|h| h.get("value").and_then(|v| v.as_str()))
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string);
        items.push(crate::download::DownloadItem {
            url: file_download_url(fdata),
            dest: mods_dir.join(&fname),
            sha1,
            sha512: None,
            size: if fsize > 0 { Some(fsize) } else { None },
            label: fname.clone(),
        });
        records.push(InstalledContent {
            filename: fname.clone(),
            source: "curseforge".into(),
            project_id: Some(pid.to_string()),
            slug: None,
            version_id: Some(fid.to_string()),
            name: Some(fname),
            version: None,
            mod_id: None,
            authors: None,
            description: None,
            installed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            size: fsize,
            icon: None,
            enabled: true,
        });
    }
    (items, records)
}

fn file_download_url(file: &Value) -> String {
    if let Some(u) = file.get("downloadUrl").and_then(|v| v.as_str()) {
        if !u.is_empty() {
            return u.to_string();
        }
    }
    let id = file.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let filename = file.get("fileName").and_then(|v| v.as_str()).unwrap_or("file.jar");
    let a = id / 1000;
    let b = id % 1000;
    format!("https://edge.forgecdn.net/files/{a}/{b}/{filename}")
}

pub fn kind_folder(kind: &str) -> &'static str {
    crate::modrinth::kind_folder(kind)
}

/// Install a CurseForge file (mod / resourcepack / shader).
pub async fn install_file(
    app: tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    mod_id: &str,
    file_id: &str,
    kind: &str,
) -> Result<Value, String> {
    install_file_replacing(app, state, instance, mod_id, file_id, kind, None).await
}

pub(crate) async fn install_file_replacing(
    app: tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    mod_id: &str,
    file_id: &str,
    kind: &str,
    replacement: Option<crate::content_replacement::Replacement>,
) -> Result<Value, String> {
    let body = cf_get_file_json(state, file_id).await?;
    let file = body.get("data").ok_or("未找到该文件")?;
    let filename = file
        .get("fileName")
        .and_then(|v| v.as_str())
        .unwrap_or("file.jar")
        .to_string();
    // `fileName` comes from the CurseForge API (untrusted); it is joined onto
    // the instance content folder, so require a plain file name.
    if !crate::fsutil::is_safe_filename(&filename) {
        return Err(format!("文件名为非法路径: {filename}"));
    }
    let url = file_download_url(file);
    let size = file.get("fileLength").and_then(|v| v.as_u64()).unwrap_or(0);
    let project_name = file
        .get("displayName")
        .and_then(|v| v.as_str())
        .unwrap_or(&filename)
        .to_string();

    let dest = state
        .instances_dir()
        .join(&instance.id)
        .join(kind_folder(kind))
        .join(&filename);
    let dest = replacement.as_ref().map_or(dest, |plan| plan.download_path());
    let sha1 = file.get("hashes").and_then(Value::as_array).and_then(|hashes| {
        let hash = hashes.iter().find(|item| item.get("algo").and_then(Value::as_u64) == Some(1))?;
        hash.get("value").and_then(Value::as_str).map(str::to_owned)
    });
    let items = vec![crate::download::DownloadItem {
        url,
        dest: dest.clone(),
        sha1,
        sha512: None,
        size: if size > 0 { Some(size) } else { None },
        label: filename.clone(),
    }];
    let task_id = state.next_task_id();
    let source = format!("CurseForge：{project_name}");
    let mut task = crate::install::TaskCtx::new(&app, instance, &source, task_id);
    task.emit("content", &format!("正在下载 {filename}…"), 0, 1);
    if let Err(error) = crate::download::download_many(app.clone(), state, task_id, "content", items).await {
        task.finish_err(&format!("安装失败：{error}"));
        return Err(error);
    }

    let slug = get(state, &format!("/mods/{mod_id}"), &[])
        .await
        .ok()
        .and_then(|b| {
            b.get("data")
                .and_then(|d| d.get("slug"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty());

    let mut record = InstalledContent {
        filename: filename.clone(),
        source: "curseforge".into(),
        project_id: Some(mod_id.to_string()),
        slug: slug.clone(),
        version_id: Some(file_id.to_string()),
        name: Some(project_name.clone()),
        version: None,
        mod_id: None,
        authors: None,
        description: None,
        installed_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        size,
        icon: cf_mod_logo(state, mod_id).await,
        enabled: true,
    };
    crate::content_metadata::fill_content_from_jar(&mut record, &dest);
    let committed = match replacement {
        Some(plan) => plan.commit(state, instance, kind, record),
        None => crate::instances::add_content(state, &instance.id, kind, record),
    };
    if let Err(error) = committed {
        task.finish_err(&format!("安装失败：{error}"));
        return Err(error);
    }
    task.finish_ok("安装完成");
    Ok(json!({ "ok": true, "filename": filename }))
}

/// Best-effort CurseForge mod logo URL.
async fn cf_mod_logo(state: &AppState, mod_id: &str) -> Option<String> {
    let body = get(state, &format!("/mods/{mod_id}"), &[]).await.ok()?;
    body.get("data")
        .and_then(|d| d.get("logo"))
        .and_then(|l| l.get("url"))
        .and_then(|u| u.as_str())
        .map(|s| s.to_string())
}

/// Install a CurseForge modpack (Forge-style zip with manifest.json).
pub async fn install_modpack(
    app: tauri::AppHandle,
    state: &AppState,
    modpack_id: &str,
    file_id: &str,
) -> Result<Value, String> {
    let task_id = state.next_task_id();
    let lease = state.jobs.register_install(task_id, &format!("@pack:{task_id}"), None)?;
    let placeholder = Instance::default();
    let mut task = crate::install::TaskCtx::new(&app, &placeholder, "整合包：CurseForge", task_id);
    task.emit("prepare", "正在读取整合包信息…", 0, 1);
    let result = async {
        install_modpack_inner(app.clone(), state, &lease, modpack_id, file_id).await
    }.await;
    match &result {
        Ok(_) => task.finish_ok("整合包安装完成"),
        Err(err) => task.finish_err(&format!("安装失败：{err}")),
    }
    result
}

async fn install_modpack_inner(
    app: tauri::AppHandle,
    state: &AppState,
    lease: &crate::runtime_jobs::InstallLease,
    modpack_id: &str,
    file_id: &str,
) -> Result<Value, String> {
    let task_id = lease.task_id;
    let file_id_owned = file_id.to_string();
    let body = lease.until_cancelled(cf_get_file_json(state, &file_id_owned)).await??;
    let file = body.get("data").ok_or("未找到该文件")?;
    let filename = file
        .get("fileName")
        .and_then(|v| v.as_str())
        .unwrap_or("modpack.zip")
        .to_string();
    let url = file_download_url(file);
    let size = file.get("fileLength").and_then(|v| v.as_u64()).unwrap_or(0);
    crate::util::log_line(&format!("[cf_modpack] 文件元数据 OK: {filename} size={size}"));

    let (_stage, pack_path) = crate::modpack::stage_pack_download(state, &filename)?;
    let items = vec![crate::download::DownloadItem {
        url,
        dest: pack_path.clone(),
        sha1: None,
        sha512: None,
        size: if size > 0 { Some(size) } else { None },
        label: filename.clone(),
    }];
    let source = "整合包：CurseForge".to_string();
    let placeholder = Instance {
        name: "CurseForge 整合包".into(),
        ..Default::default()
    };
    crate::install::emit_progress(
        &app,
        task_id,
        "modpack",
        &format!("正在下载整合包 {filename}…"),
        0,
        1,
        &placeholder,
        &source,
    );
    crate::download::download_many(app.clone(), state, task_id, "modpack", items).await?;
    crate::util::log_line("[cf_modpack] 整包 zip 下载完成");

    // ---- 公共骨架第一步：建实例 + 图标 ----
    let icon_fallback_url = lease.until_cancelled(crate::curseforge::project_info(state, modpack_id))
        .await?
        .ok()
        .and_then(|info| info.get("icon_url").and_then(|v| v.as_str()).map(|s| s.to_string()));
    let (instance, source) = crate::modpack::prepare_pack(
        state,
        crate::modpack::PackPrepareSpec {
            pack_path: pack_path.clone(),
            icon_fallback_url,
        },
        Some(lease),
    )
    .await?;

    // ---- 数据源差异部分：解析 CurseForge manifest，收集下载项与内容记录 ----
    let manifest_bytes = crate::archive::read_zip_entry(&pack_path, "manifest.json")
        .map_err(|e| format!("整合包缺少 manifest.json: {e}"))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes).map_err(|e| e.to_string())?;
    let files = manifest.get("files").and_then(|f| f.as_array()).cloned().unwrap_or_default();
    let total_files = files.len();
    crate::util::log_line(&format!("[cf_modpack] manifest 含 {total_files} 个文件"));

    // Phase 1: 逐个文件取元数据（网络部分），再交给纯函数构造清单
    let pairs = manifest_file_pairs(&manifest);
    let mut metas: Vec<(u64, u64, Value)> = Vec::with_capacity(pairs.len());
    for (idx, (pid, fid)) in pairs.iter().enumerate() {
        crate::install::emit_progress(
            &app,
            task_id,
            "modpack",
            &format!("正在获取模组信息…（{}/{total_files}）", idx + 1),
            idx + 1,
            total_files,
            &instance,
            &source,
        );
        let fid_str = fid.to_string();
        let fbody = lease.until_cancelled(cf_get_file_json(state, &fid_str)).await??;
        if let Some(fdata) = fbody.get("data") {
            metas.push((*pid, *fid, fdata.clone()));
        }
    }
    let mods_dir = state.instances_dir().join(&instance.id).join("mods");
    let (dl_items, mod_records) = build_manifest_contents(&metas, &mods_dir);

    // ---- 公共骨架第二步：下载内容 → 登记记录 → 解压 overrides →
    //      安装游戏本体 → 标记已安装（与 Modrinth 整合包共用同一实现）----
    let mods_count = mod_records.len();
    let _ = crate::modpack::install_pack_contents(
        &app,
        state,
        &instance,
        &pack_path,
        lease,
        crate::modpack::PackContentsSpec {
            source: source.clone(),
            download_label: format!("正在下载 {} 个模组…", dl_items.len()),
            downloads: dl_items,
            records: mod_records.into_iter().map(|r| ("mod".to_string(), r)).collect(),
            hash_meta: Default::default(),
            skip_prefixes: vec!["manifest.json".into(), "META-INF/".into()],
            overrides_prefix: "overrides".into(),
        },
    )
    .await?;
    crate::util::log_line(&format!("[cf_modpack] 整合包安装完成，实例 {}", instance.id));

    Ok(json!({ "ok": true, "mods": mods_count, "instanceId": instance.id }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manifest_pairs_dedupes_and_skips_incomplete() {
        let manifest = json!({
            "name": "测试包",
            "files": [
                { "projectID": 238222, "fileID": 1234567 },
                { "projectID": 238222, "fileID": 1234567 },   // 重复
                { "projectID": 394468, "fileID": 7654321, "required": true },
                { "projectID": 999999 },                       // 缺 fileID
                { "fileID": 111111 },                          // 缺 projectID
                { "projectID": 306770, "fileID": 2222222 }
            ]
        });
        let pairs = manifest_file_pairs(&manifest);
        assert_eq!(pairs.len(), 3, "应去重且跳过不完整条目: {pairs:?}");
        assert_eq!(pairs[0], (238222, 1234567));
        assert_eq!(pairs[1], (394468, 7654321));
        assert_eq!(pairs[2], (306770, 2222222));
    }

    #[test]
    fn manifest_pairs_handles_missing_files_key() {
        assert!(manifest_file_pairs(&json!({ "name": "x" })).is_empty());
        assert!(manifest_file_pairs(&json!({ "files": [] })).is_empty());
    }

    #[test]
    fn build_contents_filters_non_jar_and_fills_records() {
        let mods_dir = std::path::Path::new("I:/instances/test01/mods");
        let metas = vec![
            (
                238222u64,
                1234567u64,
                json!({
                    "id": 1234567,
                    "fileName": "jei-1.20.1.jar",
                    "fileLength": 2048,
                    "downloadUrl": "https://edge.forgecdn.net/files/1205/567/jei.jar"
                }),
            ),
            // 非 jar（配置文件等）：不该进入下载项
            (
                111u64,
                222u64,
                json!({ "id": 222, "fileName": "readme.txt", "fileLength": 10 }),
            ),
            // downloadUrl 为空：应按 fileId 拼出 CDN 地址
            (
                333u64,
                4444444u64,
                json!({ "id": 4444444, "fileName": "fallback.jar", "fileLength": 0 }),
            ),
        ];
        let (items, records) = build_manifest_contents(&metas, mods_dir);
        assert_eq!(items.len(), 2, "非 jar 应被过滤: {:?}", items.iter().map(|i| &i.label).collect::<Vec<_>>());
        assert_eq!(records.len(), 2);

        let jei = items.iter().find(|i| i.label == "jei-1.20.1.jar").unwrap();
        assert_eq!(jei.url, "https://edge.forgecdn.net/files/1205/567/jei.jar");
        assert_eq!(jei.size, Some(2048));
        assert!(jei.dest.ends_with("mods/jei-1.20.1.jar"), "dest 拼错: {:?}", jei.dest);

        let fb = items.iter().find(|i| i.label == "fallback.jar").unwrap();
        assert!(
            fb.url.starts_with("https://edge.forgecdn.net/files/4444/444/"),
            "downloadUrl 为空时应按 fileId 拼 CDN 地址，实际: {}",
            fb.url
        );
        assert_eq!(fb.size, None, "fileLength 为 0 时不应写入 size");

        let rec = records.iter().find(|r| r.filename == "jei-1.20.1.jar").unwrap();
        assert_eq!(rec.source, "curseforge");
        assert_eq!(rec.project_id.as_deref(), Some("238222"));
        assert_eq!(rec.version_id.as_deref(), Some("1234567"));
        assert_eq!(rec.size, 2048);
        assert!(rec.enabled);
    }

    #[test]
    fn parse_server_key_reads_bare_json() {
        assert_eq!(
            parse_server_key(&json!({ "apiKey": " $2a$10$abc " })),
            Some("$2a$10$abc".to_string())
        );
        assert_eq!(parse_server_key(&json!({ "apiKey": "   " })), None);
        assert_eq!(parse_server_key(&json!({ "apiKey": 12345 })), None);
        assert_eq!(parse_server_key(&json!({ "ok": true })), None);
    }

    #[test]
    fn should_fetch_server_key_respects_force_and_cache() {
        assert!(should_fetch_server_key(true, None));
        assert!(should_fetch_server_key(true, Some("cached-key")));
        assert!(should_fetch_server_key(false, None));
        assert!(!should_fetch_server_key(false, Some("cached-key")));
    }

    #[test]
    fn should_refresh_on_status_only_for_server_key_auth_errors() {
        assert!(should_refresh_on_status(true, 401));
        assert!(should_refresh_on_status(true, 403));
        assert!(!should_refresh_on_status(true, 404));
        assert!(!should_refresh_on_status(true, 429));
        assert!(!should_refresh_on_status(true, 503));
        assert!(!should_refresh_on_status(false, 401));
        assert!(!should_refresh_on_status(false, 403));
    }

    #[test]
    fn resolve_key_from_follows_priority() {
        assert_eq!(
            resolve_key_from(Some(" user "), "builtin", Some("server")),
            Some(("user".to_string(), KeySource::User))
        );
        assert_eq!(
            resolve_key_from(Some("  "), " builtin ", Some("server")),
            Some(("builtin".to_string(), KeySource::Builtin))
        );
        assert_eq!(
            resolve_key_from(None, "", Some(" server ")),
            Some(("server".to_string(), KeySource::Server))
        );
        assert_eq!(resolve_key_from(None, "   ", Some("   ")), None);
        assert_eq!(resolve_key_from(None, "", None), None);
    }

    #[test]
    fn fallback_mirror_base_from_defaults_to_mcim_and_keeps_custom() {
        assert_eq!(fallback_mirror_base_from(""), CF_MCIM_BASE);
        assert_eq!(fallback_mirror_base_from(CF_OFFICIAL_BASE), CF_MCIM_BASE);
        assert_eq!(
            fallback_mirror_base_from("https://proxy.example.com/curseforge/v1/"),
            "https://proxy.example.com/curseforge/v1"
        );
    }

    #[test]
    fn batch_file_payload_and_wrap_single_file() {
        assert_eq!(
            build_batch_file_ids_payload(" 567890 ").unwrap(),
            json!({ "fileIds": [567890u64] })
        );
        assert!(build_batch_file_ids_payload("not-a-number").is_err());

        let wrapped = wrap_single_file_from_batch(
            &json!({ "data": [{ "id": 567890, "fileName": "a.jar" }, { "id": 999 }] }),
            "567890",
        )
        .unwrap();
        assert_eq!(wrapped, json!({ "data": { "id": 567890, "fileName": "a.jar" } }));

        assert!(wrap_single_file_from_batch(&json!({ "data": [] }), "567890").is_err());
        assert!(wrap_single_file_from_batch(&json!({}), "567890").is_err());
    }

    #[test]
    fn cache_file_preserves_existing_key_on_empty_write() {
        let dir = std::env::temp_dir().join(format!("qookix_cf_test_{}", uuid::Uuid::new_v4()));
        let path = cache_path(&dir);
        assert_eq!(read_cache_file(&path), None);

        write_cache_file(&path, "  server-key-1  ");
        assert_eq!(read_cache_file(&path), Some("server-key-1".to_string()));

        // 空值写入不应覆盖已有缓存
        write_cache_file(&path, "   ");
        assert_eq!(read_cache_file(&path), Some("server-key-1".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

