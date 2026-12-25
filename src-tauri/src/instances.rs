use crate::models::{InstalledContent, Instance, InstanceGroup, LoaderType};
use crate::state::AppState;
use tauri::Emitter;

static INSTANCE_METADATA: std::sync::Mutex<()> = std::sync::Mutex::new(());



pub fn instance_path(state: &AppState, id: &str) -> std::path::PathBuf {
    state.instances_dir().join(id).join("qookix.json")
}

/// Instance ids are internally generated (8-char hex). Reject anything that
/// could escape the instances directory via path traversal before it is joined
/// onto a filesystem path or passed to `remove_dir_all`.
pub fn validate_instance_id(id: &str) -> Result<(), String> {
    if crate::fsutil::validate_id(id, "实例").is_err()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err("非法实例 ID".into());
    }
    Ok(())
}

pub fn load_instances(state: &AppState) -> Vec<Instance> {
    crate::fsutil::load_dir_entries(&state.instances_dir(), "qookix.json", |i: &Instance| i.created)
}

pub fn get_instance(state: &AppState, id: &str) -> Result<Instance, String> {
    validate_instance_id(id)?;
    let text = std::fs::read_to_string(instance_path(state, id))
        .map_err(|_| format!("实例 {id} 不存在"))?;
    serde_json::from_str(&text).map_err(|e| format!("实例数据损坏: {e}"))
}

fn save_instance(state: &AppState, instance: &Instance) -> Result<(), String> {
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    write_instance(state, instance)
}

fn write_instance(state: &AppState, instance: &Instance) -> Result<(), String> {
    let path = instance_path(state, &instance.id);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(instance).map_err(|e| e.to_string())?;
    crate::fsutil::atomic_write(&path, json.as_bytes()).map_err(|e| e.to_string())
}

pub fn edit_instance(
    state: &AppState,
    id: &str,
    update: impl FnOnce(&mut Instance) -> Result<bool, String>,
) -> Result<Instance, String> {
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    let mut instance = get_instance(state, id)?;
    if update(&mut instance)? {
        write_instance(state, &instance)?;
    }
    Ok(instance)
}

pub fn create_instance(
    state: &AppState,
    name: String,
    mc_version: String,
    loader: LoaderType,
    loader_version: Option<String>,
) -> Result<Instance, String> {
    let instance = new_instance(state, name, mc_version, loader, loader_version)?;
    save_instance(state, &instance)?;
    Ok(instance)
}

pub(crate) fn new_instance(
    state: &AppState,
    name: String,
    mc_version: String,
    loader: LoaderType,
    loader_version: Option<String>,
) -> Result<Instance, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("实例名称不能为空".into());
    }
    if mc_version.is_empty() {
        return Err("请选择 Minecraft 版本".into());
    }
    // unique short id
    let mut id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    while state.instances_dir().join(&id).exists() {
        id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    }
    Ok(Instance {
        id,
        name,
        mc_version,
        loader,
        loader_version,
        created: crate::util::now_secs(),
        installed: true,
        ..Default::default()
    })
}

pub(crate) fn publish_staged_instance(
    state: &AppState,
    instance: &Instance,
    stage: &std::path::Path,
) -> Result<(), String> {
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    let destination = state.instances_dir().join(&instance.id);
    if destination.try_exists().map_err(|error| error.to_string())? {
        return Err("实例目录已存在，请重新导入".into());
    }
    let json = serde_json::to_vec_pretty(instance).map_err(|error| error.to_string())?;
    crate::fsutil::atomic_write(&stage.join("qookix.json"), &json)
        .map_err(|error| format!("写入实例元数据失败: {error}"))?;
    std::fs::rename(stage, &destination).map_err(|error| format!("提交实例目录失败: {error}"))
}

pub fn delete_instance(state: &AppState, id: &str) -> Result<(), String> {
    validate_instance_id(id)?;
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    let _files = state.jobs.reserve_game_files(id)?;
    let dir = state.instances_dir().join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("删除实例目录失败: {e}"))?;
    }
    // remove cached version json/jar
    let ver_dir = state.versions_dir().join(id);
    if ver_dir.exists() {
        let _ = crate::fsutil::fs_best_effort("remove_dir_all", &ver_dir, std::fs::remove_dir_all(&ver_dir));
    }
    Ok(())
}

pub fn mark_installed(state: &AppState, id: &str) -> Result<(), String> {
    edit_instance(state, id, |instance| {
        let changed = !instance.installed;
        instance.installed = true;
        Ok(changed)
    }).map(|_| ())
}

pub fn update_instance(state: &AppState, patch: serde_json::Value) -> Result<Instance, String> {
    let id = patch
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or("缺少实例 id")?;
    edit_instance(state, id, |inst| {
        if let Some(v) = patch.get("name").and_then(|v| v.as_str()) {
            inst.name = v.to_string();
        }
        if let Some(v) = patch.get("alias") {
            // 别名用于 qookix://launch/<alias>：小写、仅字母数字与 -/_，空串清除。
            // 需保证全局唯一（与其他实例冲突时报错）。
            let raw = v.as_str().unwrap_or("").trim().to_ascii_lowercase();
            if raw.is_empty() {
                inst.alias = None;
            } else {
                let valid =
                    !raw.is_empty() && raw.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                if !valid {
                    return Err("别名只能包含英文字母、数字、- 和 _".into());
                }
                // 冲突检查（排除自身）
                for entry in load_instances(state) {
                    if entry.id != inst.id && entry.alias.as_deref() == Some(raw.as_str()) {
                        return Err(format!("别名已被实例「{}」占用", entry.name));
                    }
                }
                inst.alias = Some(raw);
            }
        }
        if let Some(v) = patch.get("icon").and_then(|v| v.as_str()) {
            inst.icon = if v.is_empty() { None } else { Some(v.to_string()) };
        }
        if let Some(v) = patch.get("max_memory_mb").and_then(|v| v.as_u64()) {
            inst.max_memory_mb = if v > 0 { Some(v as u32) } else { None };
        }
        if let Some(v) = patch.get("memory_mode").and_then(|v| v.as_str()) {
            inst.memory_mode = if v.is_empty() { None } else { Some(v.to_string()) };
        }
        if let Some(v) = patch.get("jvm_args").and_then(|v| v.as_str()) {
            inst.jvm_args = if v.trim().is_empty() { None } else { Some(v.to_string()) };
        }
        if let Some(v) = patch.get("game_args").and_then(|v| v.as_str()) {
            inst.game_args = if v.trim().is_empty() { None } else { Some(v.to_string()) };
        }
        if let Some(v) = patch.get("java_path") {
            inst.java_path = v.as_str().map(|s| s.to_string()).filter(|s| !s.is_empty());
        }
        if let Some(v) = patch.get("account_id") {
            inst.account_id = v.as_str().map(|s| s.to_string()).filter(|s| !s.is_empty());
        }
        if let Some(v) = patch.get("resolution") {
            if let Some(arr) = v.as_array() {
                if arr.len() == 2 {
                    let w = arr[0].as_u64().unwrap_or(0) as u32;
                    let h = arr[1].as_u64().unwrap_or(0) as u32;
                    inst.resolution = if w > 0 && h > 0 { Some((w, h)) } else { None };
                }
            }
        }
        if let Some(v) = patch.get("group") {
            let gid = v.as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            if let Some(ref gid) = gid {
                // 防止前端传入已删除/不存在的分组 id 造成"幽灵分组"
                let known = load_groups(state).iter().any(|g| g.id == *gid);
                if !known {
                    return Err("分组不存在".into());
                }
            }
            inst.group = gid;
        }
        if let Some(v) = patch.get("auto_backup_on_exit").and_then(|v| v.as_bool()) {
            inst.auto_backup_on_exit = v;
        }
        Ok(true)
    })
}

pub fn touch_last_played(state: &AppState, id: &str) {
    let result = edit_instance(state, id, |instance| {
        instance.last_played = Some(crate::util::now_secs());
        Ok(true)
    });
    crate::util::log_best_effort("touch_last_played", result);
}

/// 累加实例的累计游玩时长（秒）。游戏进程退出时由 launch.rs 的退出钩子调用，
/// 正常退出与 kill_game 强杀都会走到该钩子。
pub fn add_play_time(state: &AppState, id: &str, secs: u64) {
    if secs == 0 {
        return;
    }
    let result = edit_instance(state, id, |instance| {
        instance.total_play_time = instance.total_play_time.saturating_add(secs);
        Ok(true)
    });
    crate::util::log_best_effort("add_play_time", result);
    add_daily_play_time(state, secs);
}

/// 按天累计游玩秒数（SQLite playtime 表）。
/// day 取 `(unix + 8h) / 86400`，固定按东八区切天（主要用户群）。
pub fn add_daily_play_time(state: &AppState, secs: u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let day = (now + 8 * 3600) / 86400;
    let conn = state.db();
    let _ = crate::db::add_playtime(&conn, &day.to_string(), secs);
}

/// 读取按天游玩时长（用于统计页近 N 天曲线）
pub fn daily_play_time(state: &AppState) -> std::collections::HashMap<String, u64> {
    let conn = state.db();
    crate::db::load_playtime(&conn)
}

// ---- 单次游玩（会话）：时光机「冒险日志」按它把截图分组成"这次游玩" ----

/// 记一次游玩开始，返回会话 id（游戏进程退出时用它补结束时间）
pub fn start_play_session(state: &AppState, id: &str) -> Option<i64> {
    let conn = state.db();
    crate::db::start_play_session(&conn, id, crate::util::now_secs())
}

/// 记一次游玩结束（正常退出与强杀都会走到）
pub fn end_play_session(state: &AppState, session_id: i64) {
    let conn = state.db();
    crate::db::end_play_session(&conn, session_id, crate::util::now_secs());
}

/// 最近的游玩会话（新在前）：(id, 实例 id, 开始秒, 结束秒)
pub fn play_sessions(state: &AppState, limit: u32) -> Vec<(i64, String, u64, Option<u64>)> {
    let conn = state.db();
    crate::db::load_play_sessions(&conn, limit)
}

// ---------------------------------------------------------------------------
// Instance groups
// ---------------------------------------------------------------------------

pub fn groups_path(state: &AppState) -> std::path::PathBuf {
    state.root.join("instance_groups.json")
}

pub fn load_groups(state: &AppState) -> Vec<InstanceGroup> {
    let path = groups_path(state);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<InstanceGroup>>(&text) {
        Ok(groups) => groups,
        Err(e) => {
            let backup = path.with_extension("json.corrupt");
            let _ = std::fs::write(&backup, &text);
            crate::util::log_line(&format!(
                "[groups] 分组文件损坏，已备份到 {}：{e}",
                backup.display()
            ));
            Vec::new()
        }
    }
}

/// 分组文件的读改写串行锁：create/rename/delete/reorder 都是 load→modify→save，
/// 不加锁并发调用会互相覆盖（A56）。
static GROUPS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn save_groups(state: &AppState, groups: &[InstanceGroup]) -> Result<(), String> {
    let path = groups_path(state);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(groups).map_err(|e| e.to_string())?;
    crate::fsutil::atomic_write(&path, json.as_bytes()).map_err(|e| e.to_string())
}

/// 仅读取分组，缺失时回退为空列表（groups.json 本身就是唯一数据源）。
pub fn create_group(
    state: &AppState,
    name: String,
    color: Option<String>,
) -> Result<InstanceGroup, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("分组名称不能为空".into());
    }
    if name.len() > 40 {
        return Err("分组名称过长（最多 40 个字符）".into());
    }
    let _guard = GROUPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut groups = load_groups(state);
    if groups.iter().any(|g| g.name == name) {
        return Err("已存在同名分组".into());
    }
    let mut id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    while groups.iter().any(|g| g.id == id) {
        id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    }
    let group = InstanceGroup {
        id,
        name,
        color: color
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty()),
        created: crate::util::now_secs(),
    };
    groups.push(group.clone());
    save_groups(state, &groups)?;
    Ok(group)
}

pub fn rename_group(
    state: &AppState,
    id: &str,
    name: String,
    color: Option<String>,
) -> Result<InstanceGroup, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("分组名称不能为空".into());
    }
    if name.len() > 40 {
        return Err("分组名称过长（最多 40 个字符）".into());
    }
    let _guard = GROUPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut groups = load_groups(state);
    if groups.iter().any(|g| g.name == name && g.id != id) {
        return Err("已存在同名分组".into());
    }
    let Some(group) = groups.iter_mut().find(|g| g.id == id) else {
        return Err("分组不存在".into());
    };
    group.name = name;
    if let Some(c) = color {
        group.color = if c.trim().is_empty() { None } else { Some(c) };
    }
    let updated = group.clone();
    save_groups(state, &groups)?;
    Ok(updated)
}

/// 删除分组：其中的实例会被移回"未分组"，不会被删除。
pub fn delete_group(state: &AppState, id: &str) -> Result<(), String> {
    let _guard = GROUPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut groups = load_groups(state);
    let before = groups.len();
    groups.retain(|g| g.id != id);
    if groups.len() == before {
        return Err("分组不存在".into());
    }
    save_groups(state, &groups)?;
    for inst in load_instances(state) {
        if inst.group.as_deref() == Some(id) {
            let result = edit_instance(state, &inst.id, |instance| {
                if instance.group.as_deref() != Some(id) {
                    return Ok(false);
                }
                instance.group = None;
                Ok(true)
            });
            crate::util::log_best_effort("clear_instance_group", result);
        }
    }
    Ok(())
}

/// 按给定 id 顺序重排分组（未知 id 忽略，未列出的分组保持相对顺序追加到末尾）。
pub fn reorder_groups(state: &AppState, ids: Vec<String>) -> Result<Vec<InstanceGroup>, String> {
    let _guard = GROUPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let groups = load_groups(state);
    let mut ordered: Vec<InstanceGroup> = Vec::with_capacity(groups.len());
    for id in ids {
        if let Some(g) = groups.iter().find(|g| g.id == id) {
            if !ordered.iter().any(|o| o.id == g.id) {
                ordered.push(g.clone());
            }
        }
    }
    for g in groups {
        if !ordered.iter().any(|o| o.id == g.id) {
            ordered.push(g);
        }
    }
    save_groups(state, &ordered)?;
    Ok(ordered)
}

// ---------------------------------------------------------------------------
// Installed content tracking
// ---------------------------------------------------------------------------

pub fn list_content(state: &AppState, id: &str, kind: &str) -> Vec<InstalledContent> {
    let Ok(inst) = get_instance(state, id) else {
        return Vec::new();
    };
    into_content_records(inst, kind)
}

pub(crate) fn into_content_records(inst: Instance, kind: &str) -> Vec<InstalledContent> {
    match kind {
        "resourcepack" => inst.resource_packs,
        "shader" => inst.shaders,
        _ => inst.mods,
    }
}

pub(super) fn content_records_mut<'a>(instance: &'a mut Instance, kind: &str) -> &'a mut Vec<InstalledContent> {
    match kind {
        "resourcepack" => &mut instance.resource_packs,
        "shader" => &mut instance.shaders,
        _ => &mut instance.mods,
    }
}

pub fn add_content(state: &AppState, id: &str, kind: &str, record: InstalledContent) -> Result<(), String> {
    add_content_batch(state, id, kind, vec![record])
}

pub fn add_content_batch(state: &AppState, id: &str, kind: &str, records: Vec<InstalledContent>) -> Result<(), String> {
    edit_instance(state, id, |instance| {
        if records.is_empty() {
            return Ok(false);
        }
        let list = content_records_mut(instance, kind);
        for record in records {
            list.retain(|item| item.filename != record.filename);
            list.push(record);
        }
        Ok(true)
    }).map(|_| ())
}

pub(crate) fn replace_content_revision(
    state: &AppState,
    id: &str,
    kind: &str,
    expected: &InstalledContent,
    next: InstalledContent,
    replace_file: impl FnOnce(&dyn Fn() -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    let mut instance = get_instance(state, id)?;
    let list = content_records_mut(&mut instance, kind);
    let index = list.iter().position(|record| {
        record.filename == expected.filename
            && record.source == expected.source
            && record.project_id == expected.project_id
            && record.version_id == expected.version_id
            && record.installed_at == expected.installed_at
            && record.enabled == expected.enabled
    }).ok_or("下载期间内容记录发生变化，请重新检查更新")?;
    if list.iter().enumerate().any(|(i, entry)| i != index && entry.filename == next.filename) {
        return Err("新版本文件名已被其他内容记录占用".into());
    }
    list[index] = next;
    replace_file(&|| write_instance(state, &instance))
}

pub fn remove_content(state: &AppState, id: &str, kind: &str, filename: &str) -> Result<(), String> {
    edit_instance(state, id, |instance| {
        let list = content_records_mut(instance, kind);
        let before = list.len();
        list.retain(|item| item.filename != filename);
        Ok(before != list.len())
    }).map(|_| ())
}

pub fn set_content_enabled(state: &AppState, id: &str, kind: &str, filename: &str, enabled: bool) -> Result<(), String> {
    if !crate::fsutil::is_safe_filename(filename) {
        return Err("非法文件名".into());
    }
    let _files = state.jobs.reserve_game_files(id)?;
    let _write = INSTANCE_METADATA.lock().map_err(|_| "实例元数据不可用")?;
    let mut inst = get_instance(state, id)?;
    let list = match kind {
        "resourcepack" => &mut inst.resource_packs,
        "shader" => &mut inst.shaders,
        _ => &mut inst.mods,
    };
    let Some(item) = list.iter_mut().find(|c| c.filename == filename) else {
        return Err("内容记录不存在".into());
    };
    let folder = crate::modrinth::kind_folder(kind);
    let dir = state.instances_dir().join(id).join(folder);
    let active = dir.join(filename);
    let disabled = dir.join(format!("{filename}.disabled"));
    if enabled {
        if !active.is_file() && disabled.is_file() {
            std::fs::rename(&disabled, &active).map_err(|e| e.to_string())?;
        }
    } else {
        if active.is_file() {
            std::fs::rename(&active, &disabled).map_err(|e| e.to_string())?;
        }
    }
    item.enabled = enabled;
    write_instance(state, &inst)
}

// ---------------------------------------------------------------------------
// Import an existing `.minecraft` folder as a new instance
// ---------------------------------------------------------------------------

/// How user data from the source `.minecraft` folder is migrated.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub enum ImportMode {
    /// Copy files (uses disk space, fully independent).
    Copy,
    /// Create symbolic links (no extra disk space, but the original folder
    /// must stay on the same machine / volume).
    Symlink,
}

/// Every version found under the `versions/` subfolder, with its size.
/// A `.minecraft` folder can hold several versions; the user picks one.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MinecraftVersionInfo {
    /// The version id (from the version json `id`, preferring `inheritsFrom`
    /// for Forge/NeoForge so we get the real MC version).
    pub id: String,
    /// The literal folder name under `versions/` (e.g. `1.20.1-forge-47.1.0`).
    /// This is the source folder we actually migrate; `id` may be the resolved
    /// vanilla base after `inheritsFrom`.
    pub raw_id: String,
    /// `true` when this entry is a modded profile that inherits from a vanilla
    /// version (e.g. forge / neoforge). The displayed `id` is then the vanilla
    /// base version.
    pub inherits_base: bool,
    /// Detected loader for this specific version (forge / neoforge / fabric /
    /// quilt / vanilla), derived from the version json.
    pub loader: String,
    /// The loader's own version (e.g. `47.1.0` for forge), if it can be parsed
    /// from the version json id.
    pub loader_version: Option<String>,
    /// Size on disk of the whole `versions/<name>/` directory.
    pub size_bytes: u64,
}

/// Download-size estimate for a given MC version (client + libraries + assets).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MinecraftDownloadEstimate {
    pub download_files: u64,
    pub download_bytes: u64,
    /// True when the remote asset index was fetched and its object count is known.
    pub assets_known: bool,
}

/// Migration-size estimate for a set of chosen versions: the shared user-data
/// directories (copied once per created instance) plus each selected version
/// folder. Computed only after the user selects versions.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct ImportSizeEstimate {
    pub import_files: u64,
    pub import_bytes: u64,
}

// `MinecraftVersionInfo` is defined above (line ~263).

/// User-data entries that should be migrated from a `.minecraft` folder.
/// We use an allow-list so we never accidentally swallow the launcher's own
/// huge cache. `versions` is included because the per-version jars/json are
/// part of the user's setup and would be missing after the import.
const IMPORT_DIRS: &[&str] = &[
    "saves",
    "mods",
    "config",
    "resourcepacks",
    "shaderpacks",
    "screenshots",
    "logs",
    "crash-reports",
    "mods-old",
    "mods-disabled",
];
const IMPORT_FILES: &[&str] = &[
    "options.txt",
    "optionsof.txt",
    "optionsshaders.txt",
    "servers.dat",
    "servers.json",
    "launcher_profiles.json",
    "usercache.json",
    "usernamecache.json",
];

/// Recursively walk `dir`, calling `on_file` for every regular file found
/// (with its size). Used to stream live file-count progress to the UI.
fn walk_dir(dir: &std::path::Path, on_file: &mut dyn FnMut(u64)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_dir(&p, on_file);
        } else if p.is_file() {
            if let Ok(m) = std::fs::metadata(&p) {
                on_file(m.len());
            }
        }
    }
}

/// Detect the loader + its version from a version json. We inspect, in order of
/// reliability:
///   1. the `libraries` artifacts (e.g. `net.minecraftforge:forge:1.20.1-47.1.0`,
///      `org.quiltmc:quilt-loader:...`, `net.fabricmc:fabric-loader:0.15.11`,
///      `net.neoforged:neoforge:...`)
///   2. the `mainClass` (knot / FML / Quilt / launchwrapper markers)
///   3. the version `id` itself (`1.20.1-forge-47.1.0`,
///      `1.16.5-Fabric 0.15.11-OptiFine_G8`, `1.21.8-OptiFine_J6_pre8` ...)
fn detect_loader(
    json: &serde_json::Value,
    id: &str,
    inherits_base: bool,
) -> (&'static str, Option<String>) {
    let main_class = json
        .get("mainClass")
        .and_then(|x| x.as_str())
        .unwrap_or("");

    // 1) scan libraries (most reliable source of loader + version)
    if let Some(libs) = json.get("libraries").and_then(|l| l.as_array()) {
        for lib in libs {
            let name = lib
                .get("name")
                .and_then(|n| n.as_str())
                .or_else(|| lib.as_str())
                .unwrap_or("");
            let lower = name.to_lowercase();
            if lower.contains("neoforge") || lower.contains("net.neoforged") {
                return ("neoforge", extract_loader_version(name));
            }
            if lower.contains(":forge:") || lower.contains("net.minecraftforge") {
                return ("forge", extract_loader_version(name));
            }
            if lower.contains("fabric-loader") || lower.contains("net.fabricmc") {
                return ("fabric", extract_loader_version(name));
            }
            if lower.contains("quilt-loader") || lower.contains("org.quiltmc") {
                return ("quilt", extract_loader_version(name));
            }
        }
    }

    // 2) mainClass
    let mc = main_class.to_lowercase();
    if mc.contains("fabric") {
        return ("fabric", None);
    }
    if mc.contains("quilt") {
        return ("quilt", None);
    }
    if mc.contains("forge") || mc.contains("fml") {
        return ("forge", None);
    }

    // 3) version id markers (case-insensitive; allow spaces, e.g. "Fabric 0.15.11")
    let lower_id = id.to_lowercase();
    if lower_id.contains("neoforge") || lower_id.contains("neo-forge") {
        return ("neoforge", parse_loader_version(id, "neoforge"));
    }
    if lower_id.contains("fabric") {
        return ("fabric", parse_loader_version(id, "fabric"));
    }
    if lower_id.contains("quilt") {
        return ("quilt", parse_loader_version(id, "quilt"));
    }
    if lower_id.contains("forge") {
        return ("forge", parse_loader_version(id, "forge"));
    }
    // OptiFine is not a standalone loader (it rides on vanilla / forge); mark it
    // so the UI can show it distinctly, but it installs as vanilla.
    if lower_id.contains("optifine") {
        return ("optifine", None);
    }

    // 4) inherits a vanilla base but no loader marker -> still vanilla
    let _ = inherits_base;
    ("vanilla", None)
}

/// From a maven artifact like `net.minecraftforge:forge:1.20.1-47.1.0`, return
/// the version portion (`1.20.1-47.1.0`). Returns None if it isn't a
/// `group:artifact:version` triplet.
fn extract_loader_version(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() >= 3 {
        Some(parts[2].to_string())
    } else {
        None
    }
}

/// Extract the loader version from a free-form version id. Handles both
/// hyphen styles (`1.20.1-forge-47.1.0`) and space styles
/// (`1.16.5-Fabric 0.15.11-OptiFine_G8`). Returns None if nothing follows the
/// loader keyword.
fn parse_loader_version(id: &str, loader: &str) -> Option<String> {
    let lower = id.to_lowercase();
    let kw = loader.to_lowercase();
    // find the loader keyword (may be followed by '-' or ' ')
    if let Some(pos) = lower.find(&kw) {
        let after = &id[pos + kw.len()..];
        // skip a single separator char (- or space)
        let rest = after
            .strip_prefix('-')
            .or_else(|| after.strip_prefix(' '))
            .unwrap_or(after);
        // take up to the next '-' (which begins the OptiFine / extra suffix)
        let ver: String = rest
            .chars()
            .take_while(|c| *c != '-')
            .collect();
        if ver.is_empty() {
            None
        } else {
            Some(ver)
        }
    } else {
        None
    }
}

/// Resolve a single installed version from its `versions/<name>/` directory.
fn one_version(dir_path: &std::path::Path, name: &str) -> MinecraftVersionInfo {
    let json_path = dir_path.join(format!("{name}.json"));
    // The raw version id, e.g. `1.20.1-forge-47.1.0`. This is what we use to
    // detect the loader, because the loader marker lives in it.
    let mut raw_id = name.to_string();
    // The "real" MC version to install/display: for a modded profile this is the
    // `inheritsFrom` vanilla base (e.g. `1.20.1`).
    let mut id = name.to_string();
    let mut inherits_base = false;
    let mut loader = "vanilla".to_string();
    let mut loader_version = None;
    if let Ok(content) = std::fs::read_to_string(&json_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(s) = v.get("id").and_then(|x| x.as_str()) {
                raw_id = s.to_string();
                id = raw_id.clone();
            }
            if let Some(inherits) = v.get("inheritsFrom").and_then(|x| x.as_str()) {
                id = inherits.to_string();
                inherits_base = true;
            }
            // Detect using the RAW id (keeps the `-forge-` / `-fabric-` marker),
            // the libraries, and the mainClass.
            let (l, lv) = detect_loader(&v, &raw_id, inherits_base);
            loader = l.to_string();
            loader_version = lv;
            // `install_game` resolves the vanilla base via mcmeta, which only
            // knows standard Mojang versions. Modded profiles without an
            // `inheritsFrom` (e.g. standalone OptiFine / old Forge) must have
            // their id rewritten to the vanilla base extracted from the raw id,
            // otherwise `fetch_version_json` fails with "未找到 Minecraft 版本".
            if !inherits_base && loader != "vanilla" {
                // standalone modded json (e.g. OptiFine `1.16.5-OptiFine_HD_U_G8`):
                // strip the loader suffix to get the vanilla base Mojang knows.
                let base: String = raw_id
                    .chars()
                    .take_while(|c| *c != '-')
                    .collect();
                if !base.is_empty() {
                    id = base;
                    inherits_base = true;
                }
            }
        }
    }
    // NOTE: we deliberately do NOT walk the version folder here to compute
    // `size_bytes` — that would defeat the "list versions first, stats later"
    // flow. The migration size is computed on demand in `estimate_import_size`
    // once the user has selected versions. The field is left at 0 here.
    let size_bytes = 0u64;
    MinecraftVersionInfo {
        id,
        raw_id: name.to_string(),
        inherits_base,
        loader,
        loader_version,
        size_bytes,
    }
}

/// Visit every installed version under `versions/`, one at a time, so the
/// caller can emit each as it is discovered.
pub fn for_each_version(source: &std::path::Path, mut on_version: impl FnMut(MinecraftVersionInfo)) {
    let versions_dir = source.join("versions");
    let Ok(entries) = std::fs::read_dir(&versions_dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let dir_path = e.path();
        if !dir_path.is_dir() {
            continue;
        }
        on_version(one_version(&dir_path, &name));
    }
}

/// Validate the source folder. The actual scanning is streamed via events;
/// this only guards against a non-folder input.
pub fn scan_minecraft_import(source: &std::path::Path) -> Result<(), String> {
    if !source.is_dir() {
        return Err("所选路径不是一个文件夹".into());
    }
    Ok(())
}

/// Estimate the download size (client + libraries + assets index) for a single
/// MC version. Only hits the network; does not touch the disk.
pub async fn estimate_download(
    state: &AppState,
    mc_version: &str,
) -> MinecraftDownloadEstimate {
    let mut out = MinecraftDownloadEstimate {
        download_files: 0,
        download_bytes: 0,
        assets_known: false,
    };
    if mc_version.is_empty() {
        return out;
    }
    if let Ok(vanilla) = crate::mcmeta::fetch_version_json(state, mc_version).await {
        if let Some(client) = &vanilla.downloads.client {
            out.download_files += 1;
            out.download_bytes += client.size;
        }
        let features = std::collections::HashMap::new();
        for lib in &vanilla.libraries {
            if !crate::util::rules_allow(lib.rules.as_deref().unwrap_or(&[]), &features) {
                continue;
            }
            if let Some(art) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                out.download_files += 1;
                out.download_bytes += art.size;
            }
        }
        if let Some(index) = &vanilla.asset_index {
            out.download_files += 1;
            out.download_bytes += index.size;
            out.assets_known = true;
        }
    }
    out
}

/// Migration-size estimate for a chosen set of versions, computed on demand
/// (after the user selects versions) rather than up-front. Counts the shared
/// user-data directories once and multiplies by the number of instances that
/// will be created, then adds each selected version folder's size.
pub fn estimate_import_size(source: &std::path::Path, raw_ids: &[String]) -> ImportSizeEstimate {
    let mut shared_files = 0u64;
    let mut shared_bytes = 0u64;
    for d in IMPORT_DIRS {
        let p = source.join(d);
        if p.is_dir() {
            walk_dir(&p, &mut |len| {
                shared_files += 1;
                shared_bytes += len;
            });
        }
    }
    for f in IMPORT_FILES {
        let p = source.join(f);
        if p.is_file() {
            if let Ok(m) = std::fs::metadata(&p) {
                shared_files += 1;
                shared_bytes += m.len();
            }
        }
    }
    let mut ver_files = 0u64;
    let mut ver_bytes = 0u64;
    for raw in raw_ids {
        let vd = source.join("versions").join(raw);
        if vd.is_dir() {
            walk_dir(&vd, &mut |len| {
                ver_files += 1;
                ver_bytes += len;
            });
        }
    }
    let n = raw_ids.len().max(1) as u64;
    ImportSizeEstimate {
        import_files: shared_files * n + ver_files,
        import_bytes: shared_bytes * n + ver_bytes,
    }
}

/// Create an instance from an existing `.minecraft` folder.
/// Import an existing `.minecraft` folder as one or more instances. When
/// `mc_versions` contains several entries, a separate instance is created for
/// each version (all sharing the same migration of the source folder).
///
/// `raw_ids` are the literal folder names under `versions/` (what we migrate
/// from); `mc_versions` are the resolved install/display versions (vanilla base
/// for modded profiles). `loaders` / `loader_versions` are aligned by index.
pub async fn import_minecraft_folder(
    app: tauri::AppHandle,
    state: &AppState,
    source: std::path::PathBuf,
    _name: String,
    raw_ids: Vec<String>,
    mc_versions: Vec<String>,
    loaders: Vec<String>,
    loader_versions: Vec<Option<String>>,
    mode: ImportMode,
) -> Result<Vec<crate::models::InstallPlan>, String> {
    if !source.is_dir() {
        return Err("所选路径不是一个文件夹".into());
    }
    // Resolve the version list. Each entry is (raw_id, mc_version, loader, lv).
    // `raw_id` is the literal folder name under versions/ we migrate from.
    let versions: Vec<(String, String, String, Option<String>)> =
        if mc_versions.is_empty() {
            let mut all = Vec::new();
            crate::instances::for_each_version(&source, |v| {
                all.push((v.raw_id, v.id, v.loader, v.loader_version));
            });
            if all.is_empty() {
                return Err("无法从文件夹识别游戏版本，请手动选择版本后重试".into());
            }
            all
        } else {
            // align the supplied raw-ids/loaders/loader-versions with the chosen versions
            mc_versions
                .into_iter()
                .enumerate()
                .map(|(i, ver)| {
                    let raw = raw_ids.get(i).cloned().unwrap_or_else(|| ver.clone());
                    let loader = loaders.get(i).cloned().unwrap_or_else(|| "vanilla".into());
                    let lv = loader_versions.get(i).cloned().flatten();
                    (raw, ver, loader, lv)
                })
                .collect::<Vec<_>>()
        };

    // `raw_ver` is joined onto `source/versions/` during migration; reject any
    // value that could escape that folder via path traversal.
    for (raw, ..) in &versions {
        if raw.is_empty()
            || raw == "."
            || raw == ".."
            || raw.contains("..")
            || raw.contains('/')
            || raw.contains('\\')
            || raw.contains(':')
        {
            return Err("非法的版本文件夹名".into());
        }
    }

    let link = mode == ImportMode::Symlink;
    let total = versions.len() as u64;
    let mut plans = Vec::new();
    for (idx, (raw_ver, ver, loader_str, lv)) in versions.iter().enumerate() {
        let loader = match loader_str.as_str() {
            "fabric" => crate::models::LoaderType::Fabric,
            "quilt" => crate::models::LoaderType::Quilt,
            "forge" => crate::models::LoaderType::Forge,
            "neoforge" => crate::models::LoaderType::NeoForge,
            _ => crate::models::LoaderType::Vanilla,
        };
        let inst_name = raw_ver.clone();
        let _ = app.emit(
            "import://progress",
            serde_json::json!({
                "phase": "migrate",
                "current": idx as u64 + 1,
                "total": total,
                "name": inst_name,
                "done": false
            }),
        );
        let plan = import_one(
            app.clone(),
            state,
            &source,
            inst_name.clone(),
            raw_ver.clone(),
            ver.clone(),
            loader,
            lv.clone(),
            link,
        )
        .await?;
        plans.push(plan);
        let _ = app.emit(
            "import://progress",
            serde_json::json!({
                "phase": "done",
                "current": idx as u64 + 1,
                "total": total,
                "name": inst_name.clone(),
                "done": true
            }),
        );
    }
    Ok(plans)
}

/// Create a single instance from the import source and install its game core.
/// `raw_ver` is the literal source folder name under `versions/`; `mc_version`
/// is the resolved install version (vanilla base for modded profiles), used for
/// the instance record and mcmeta lookup. The source version folder is migrated
/// into `versions/<instance.id>/` and its json/jar renamed to `<instance.id>`
/// so the launcher's normal launch path can find it.
async fn import_one(
    app: tauri::AppHandle,
    state: &AppState,
    source: &std::path::Path,
    name: String,
    raw_ver: String,
    mc_version: String,
    loader: LoaderType,
    loader_version: Option<String>,
    link: bool,
) -> Result<crate::models::InstallPlan, String> {
    let mut instance = new_instance(state, name, mc_version, loader, loader_version)?;
    instance.installed = false;
    instance.is_symlink = link;
    instance.source_path = if link {
        Some(source.to_string_lossy().to_string())
    } else {
        None
    };
    let bgs = ["amber", "blue", "green", "purple", "red", "slate", "dark"];
    let pick = bgs[uuid::Uuid::new_v4().as_u128() as usize % bgs.len()];
    instance.icon = Some(format!("bg:{pick}"));
    save_instance(state, &instance)?;
    let dest = state.instances_dir().join(&instance.id);
    // becomes true if a requested symlink had to fall back to a copy
    let mut symlink_fallback = false;

    // ---- migrate shared user data (saves, mods, config, ...) ----
    if !dest.exists() {
        std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    }
    {
        let mut migrated = 0u64;
        // In symlink mode, only the version folder is linked — NOT the shared
        // user-data dirs (mods/resourcepacks/config/…).  Those are shared across
        // versions in the source .minecraft and linking them would cause content
        // to "bleed" between instances.
        //
        // `saves` is the deliberate exception: it is always *copied*, even in
        // symlink mode.  A freshly imported instance with zero worlds looks
        // broken to the user, and linking a live saves directory would let the
        // game write straight into the original folder (region files,
        // level.dat, session.lock).  Copying keeps the imported worlds visible
        // and keeps the source untouched.
        for d in IMPORT_DIRS {
            let src = source.join(d);
            if !src.is_dir() {
                continue;
            }
            let is_saves = *d == "saves";
            if link && !is_saves {
                continue;
            }
            let dst = dest.join(d);
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            migrate_tree(&src, &dst, link && !is_saves, &mut symlink_fallback)?;
            migrated += 1;
        }
        // Shared config files (options.txt / servers.dat …) are only migrated
        // in copy mode — linking them would let one instance rewrite another
        // instance's settings in the source folder.
        if !link {
            for f in IMPORT_FILES {
                let src = source.join(f);
                if src.is_file() {
                    crate::fsutil::copy_or_link(&src, &dest.join(f), link, &mut symlink_fallback)?;
                    migrated += 1;
                }
            }
        }
        let _ = migrated;
    }

    // ---- migrate ONLY the selected version's folder, never the whole versions/ ----
    // Version files (<id>.json / <id>.jar) are placed directly in instances/<id>/
    // (flattened layout) so resolve_version_dir finds them without nesting.
    let src_ver = source.join("versions").join(&raw_ver);
    if src_ver.is_dir() {
        migrate_version_dir(&src_ver, &dest, &instance.id, &raw_ver, link, &mut symlink_fallback)?;
    }

    // In symlink mode, warn if the source version had no version-isolation
    // (no mods/saves inside versions/<ver>/).  The shared root-level mods are
    // intentionally not linked to avoid content bleed between instances; saves
    // are always copied, so they are excluded from this warning.
    if link && src_ver.is_dir() {
        let has_isolation = IMPORT_DIRS.iter().any(|d| *d != "saves" && src_ver.join(d).is_dir());
        if !has_isolation {
            let _ = app.emit("import://warning", serde_json::json!({
                "name": raw_ver,
                "message": "未开启版本隔离：mods / 材质包 / 配置等共享内容未导入（存档已单独复制到实例）",
            }));
        }
    }

    // make sure standard folders exist
    for sub in ["mods", "shaderpacks", "resourcepacks", "saves", "screenshots", "config"] {
        let _ = crate::fsutil::fs_best_effort("create_dir_all", &dest.join(sub), std::fs::create_dir_all(dest.join(sub)));
    }

    // ---- reuse libraries & assets from source to avoid re-downloading ----
    reuse_runtime_files(&source.join("libraries"), &state.libraries_dir());
    reuse_runtime_files(&source.join("assets"), &state.assets_dir());

    // ---- install the game (client / libraries / assets / loader) ----
    let mut plan = crate::install::install_game(app.clone(), state, &instance, None).await?;
    plan.symlink_fallback = symlink_fallback;
    // 最后核对一次存档：源里明显有世界、实例里却一个都没有时给出带绝对路径的
    // 提示，而不是让用户进游戏后对着空的世界列表发呆。
    warn_if_saves_missing(&app, &instance.name, source, &src_ver, &dest);
    Ok(plan)
}

/// `dir` 下是否至少有一个子目录（世界文件夹）。空的 `saves` 或只剩零散文件
/// 都算没有存档。
fn dir_has_worlds(dir: &std::path::Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| e.path().is_dir())
}

/// 导入结束后核对存档落位。这是「导入别的启动器的实例，游戏里找不到存档」
/// 最常见的表现：源启动器把游戏目录/存档放到了别处，而导入只认 `.minecraft`
/// 根（或所选版本文件夹）。此时源文件都还在，给用户一条可以照着做的提示。
fn warn_if_saves_missing(
    app: &tauri::AppHandle,
    name: &str,
    source: &std::path::Path,
    src_ver: &std::path::Path,
    dest: &std::path::Path,
) {
    let dest_saves = dest.join("saves");
    if dir_has_worlds(&dest_saves) {
        return;
    }
    let warn = |message: String| {
        let _ = app.emit(
            "import://warning",
            serde_json::json!({ "name": name, "message": message }),
        );
    };

    // 1) 直系候选：源根 saves / 所选那个版本目录里的 saves
    if let Some(expected) = [source.join("saves"), src_ver.join("saves")]
        .into_iter()
        .find(|p| dir_has_worlds(p))
    {
        warn(format!(
            "源目录里有存档但没落到本实例（{}），可把其中的世界文件夹手动复制到 {}",
            expected.display(),
            dest_saves.display()
        ));
        return;
    }

    // 2) 存档在别的版本目录里：源开启了版本隔离，但导入时勾选的不是那个版本。
    //    这时用户的 mods / 存档都还留在 versions/<另一个版本>/ 下。
    let versions_dir = source.join("versions");
    let mut elsewhere: Vec<String> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&versions_dir) {
        for e in rd.flatten() {
            let saves = e.path().join("saves");
            if dir_has_worlds(&saves) {
                elsewhere.push(saves.display().to_string());
            }
        }
    }
    if elsewhere.is_empty() {
        // 源里本来就没有存档，不提示，避免每次导入都误报
        return;
    }
    elsewhere.truncate(3);
    warn(format!(
        "未在所选版本下找到存档，但以下位置有存档：{}。可重新导入对应版本，或把这些世界文件夹手动复制到 {}",
        elsewhere.join("、"),
        dest_saves.display()
    ));
}

/// Copy files from src to dst, skipping files that already exist with the same size.
/// Used to reuse libraries/assets from the source .minecraft so install_game doesn't re-download them.
fn reuse_runtime_files(src: &std::path::Path, dst: &std::path::Path) {
    if !src.is_dir() { return; }
    let _ = crate::fsutil::fs_best_effort("create_dir_all", &dst, std::fs::create_dir_all(&dst));
    let entries = match std::fs::read_dir(src) { Ok(e) => e, Err(_) => return };
    for entry in entries.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            reuse_runtime_files(&p, &target);
        } else if p.is_file() {
            let src_size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let need_copy = match std::fs::metadata(&target) {
                Ok(m) => m.len() != src_size,
                Err(_) => true,
            };
            if need_copy {
                let _ = crate::fsutil::fs_best_effort("create_dir_all", &target, std::fs::create_dir_all(target.parent().unwrap_or(dst)));
                let _ = crate::fsutil::fs_best_effort("copy", &target, std::fs::copy(&p, &target));
            }
        }
    }
}

/// Recursively copy or symlink a directory tree. `fallback` is set to true if
/// any symlink attempt had to fall back to a copy (OS denied the privilege).
fn migrate_tree(src: &std::path::Path, dst: &std::path::Path, link: bool, fallback: &mut bool) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let entries = std::fs::read_dir(src).map_err(|e| e.to_string())?;
    for e in entries.flatten() {
        let p = e.path();
        let name = match p.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        let target = dst.join(&name);
        if p.is_dir() {
            migrate_tree(&p, &target, link, fallback)?;
        } else if p.is_file() {
            crate::fsutil::copy_or_link(&p, &target, link, fallback)?;
        }
    }
    Ok(())
}

/// Migrate a single source version folder into `versions/<instance_id>/`,
/// renaming its `<raw_ver>.json` -> `<instance_id>.json` (and rewriting the
/// internal `id`) and `<raw_ver>.jar` -> `<instance_id>.jar`, so the launcher's
/// launch path (which looks up `versions/<id>/<id>.json`) can find it.
fn migrate_version_dir(
    src: &std::path::Path,
    dst: &std::path::Path,
    instance_id: &str,
    raw_ver: &str,
    link: bool,
    fallback: &mut bool,
) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let entries = std::fs::read_dir(src).map_err(|e| e.to_string())?;
    for e in entries.flatten() {
        let p = e.path();
        let name = match p.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        // Rename the version json and rewrite its internal `id` so launch.rs
        // resolves `versions/<instance_id>/<instance_id>.json`.
        if name == format!("{raw_ver}.json") {
            let target = dst.join(format!("{instance_id}.json"));
            let content = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("id".into(), serde_json::Value::String(instance_id.to_string()));
                    let _ = std::fs::write(&target, serde_json::to_string_pretty(&v).unwrap_or(content));
                    continue;
                }
            }
            crate::fsutil::copy_or_link(&p, &target, link, fallback)?;
            continue;
        }
        // Rename the client jar to match the instance id.
        if name == format!("{raw_ver}.jar") {
            let target = dst.join(format!("{instance_id}.jar"));
            crate::fsutil::copy_or_link(&p, &target, link, fallback)?;
            continue;
        }
        let target = dst.join(&name);
        if p.is_dir() {
            // 版本目录里自带的 saves（版本隔离的存档）即使在外层是链接模式也
            // 强制真实复制：游戏运行时会持续写入 region / level.dat /
            // session.lock，链接过去等于直接改原始目录。
            let dir_link = link && name != "saves";
            migrate_tree(&p, &target, dir_link, fallback)?;
        } else if p.is_file() {
            crate::fsutil::copy_or_link(&p, &target, link, fallback)?;
        }
    }
    // 确保版本 json 文件名为 <instance_id>.json（源文件名可能不匹配 raw_ver）
    let target_json = dst.join(format!("{instance_id}.json"));
    if !target_json.exists() {
        if let Ok(entries) = std::fs::read_dir(dst) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".json") && name != format!("{instance_id}.json") {
                    let src_path = e.path();
                    if let Ok(content) = std::fs::read_to_string(&src_path) {
                        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&content) {
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert("id".into(), serde_json::Value::String(instance_id.to_string()));
                                let _ = std::fs::write(&target_json, serde_json::to_string_pretty(&v).unwrap_or(content));
                                let _ = std::fs::remove_file(&src_path);
                                break;
                            }
                        }
                    }
                    let _ = std::fs::rename(&src_path, &target_json);
                    break;
                }
            }
        }
    }
    // 确保版本 jar 文件名为 <instance_id>.jar
    let target_jar = dst.join(format!("{instance_id}.jar"));
    if !target_jar.exists() {
        if let Ok(entries) = std::fs::read_dir(dst) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.ends_with(".jar") && name != format!("{instance_id}.jar") {
                    let _ = std::fs::rename(e.path(), &target_jar);
                    break;
                }
            }
        }
    }
    Ok(())
}
