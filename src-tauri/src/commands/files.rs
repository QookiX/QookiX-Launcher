use crate::fsutil::{self, CreatedEntry, DirectoryListing, FileDocument, FileInfo, RenamedEntry};
use crate::models::*;
use crate::state::AppState;
use tauri::Emitter;
use tauri::Manager;
use tauri::State;

// Instance file manager
// ---------------------------------------------------------------------------

/// 实例文件管理器的路径解析：先校验实例 ID，再把相对路径约束在实例目录内。
fn resolve_instance_path(
    state: &AppState,
    instance_id: &str,
    rel: &str,
) -> Result<std::path::PathBuf, String> {
    fsutil::validate_id(instance_id, "实例")?;
    fsutil::resolve_in_dir(&state.instances_dir().join(instance_id), rel, "实例")
}

/// List the contents of any directory inside an instance folder.
#[tauri::command]
pub async fn list_instance_dir(
    state: State<'_, AppState>,
    instance_id: String,
    rel: String,
) -> Result<DirectoryListing, String> {
    let dir = resolve_instance_path(&state, &instance_id, &rel)?;
    if !dir.is_dir() {
        return Err("不是一个目录".into());
    }
    let base = rel.clone();
    let entries = tokio::task::spawn_blocking(move || fsutil::list_dir(&dir, &base))
        .await
        .map_err(|e| e.to_string())??;
    Ok(DirectoryListing { rel, entries })
}

/// Read a text file inside an instance folder for the built-in editor.
#[tauri::command]
pub fn read_instance_file(
    state: State<AppState>,
    instance_id: String,
    rel: String,
) -> Result<FileDocument, String> {
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    fsutil::read_text(&path, &rel)
}

/// 读取启动器捕获的游戏实时 stdout/stderr（logs/<id>-live.log），
/// 没有则退回最新的 <id>-*.log。自动修复时用它给 AI 看真实崩溃栈。
#[tauri::command]
pub fn read_launch_log(state: State<AppState>, instance_id: String) -> Result<String, String> {
    fsutil::validate_id(&instance_id, "实例")?;
    let dir = state.logs_dir();
    let mut path = dir.join(format!("{instance_id}-live.log"));
    if !path.exists() {
        let prefix = format!("{instance_id}-");
        let mut candidates: Vec<_> = std::fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name().to_string_lossy().starts_with(&prefix)
                    && e.path().extension().and_then(|x| x.to_str()) == Some("log")
            })
            .collect();
        candidates.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        if let Some(last) = candidates.last() {
            path = last.path();
        }
    }
    if !path.exists() {
        return Ok(String::new());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 12000 {
        Ok(chars[chars.len() - 12000..].iter().collect())
    } else {
        Ok(text)
    }
}

/// Write text content back to a file inside an instance folder.
#[tauri::command]
pub fn write_instance_file(
    state: State<AppState>,
    instance_id: String,
    rel: String,
    content: String,
) -> Result<FileInfo, String> {
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    fsutil::write_text(&path, &rel, content)
}

/// Create a new empty file or a new folder inside an instance folder.
#[tauri::command]
pub fn create_instance_entry(
    state: State<AppState>,
    instance_id: String,
    rel: String,
    is_dir: bool,
) -> Result<CreatedEntry, String> {
    let last = rel.rsplit('/').next().unwrap_or("");
    fsutil::validate_name(last)?;
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    if path.exists() {
        return Err("已存在同名的文件或文件夹".into());
    }
    if is_dir {
        std::fs::create_dir_all(&path).map_err(|e| format!("创建文件夹失败: {e}"))?;
    } else {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        std::fs::File::create_new(&path).map_err(|e| format!("创建文件失败: {e}"))?;
    }
    Ok(CreatedEntry { rel, is_dir })
}

/// Delete a file or a folder (recursively) inside an instance folder.
#[tauri::command]
pub fn delete_instance_path(
    state: State<AppState>,
    instance_id: String,
    rel: String,
) -> Result<(), String> {
    if rel.trim_matches(|c: char| c.is_whitespace() || c == '/' || c == '\\').is_empty() {
        return Err("不能删除实例根目录".into());
    }
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    if !path.exists() {
        return Err("文件或文件夹不存在".into());
    }
    if path.is_dir() {
        std::fs::remove_dir_all(&path).map_err(|e| format!("删除文件夹失败: {e}"))?;
    } else {
        std::fs::remove_file(&path).map_err(|e| format!("删除文件失败: {e}"))?;
    }
    Ok(())
}

/// Rename a file or folder inside an instance folder.
#[tauri::command]
pub fn rename_instance_path(
    state: State<AppState>,
    instance_id: String,
    rel: String,
    new_name: String,
) -> Result<RenamedEntry, String> {
    if rel.trim_matches(|c: char| c.is_whitespace() || c == '/' || c == '\\').is_empty() {
        return Err("不能重命名实例根目录".into());
    }
    fsutil::validate_name(&new_name)?;
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    if !path.exists() {
        return Err("文件或文件夹不存在".into());
    }
    let parent = path.parent().ok_or("无法重命名该路径")?;
    let target = parent.join(new_name.trim());
    if target.exists() {
        return Err("已存在同名的文件或文件夹".into());
    }
    std::fs::rename(&path, &target).map_err(|e| format!("重命名失败: {e}"))?;
    let parent_rel = match rel.rfind('/') {
        Some(i) => rel[..i].to_string(),
        None => String::new(),
    };
    let new_rel = if parent_rel.is_empty() {
        new_name.trim().to_string()
    } else {
        format!("{}/{}", parent_rel, new_name.trim())
    };
    Ok(RenamedEntry { rel: new_rel, name: new_name.trim().to_string() })
}

/// Open the path (or its parent folder for files) in the system file manager.
#[tauri::command]
pub fn reveal_instance_path(
    app: tauri::AppHandle,
    state: State<AppState>,
    instance_id: String,
    rel: String,
) -> Result<(), String> {
    let path = resolve_instance_path(&state, &instance_id, &rel)?;
    fsutil::reveal(&app, &path)
}

/// 在系统文件管理器中定位一个数据目录内的绝对路径（如时光机截图）。
/// 校验路径规范化后仍在数据根目录下，避免前端定位任意系统路径。
#[tauri::command]
pub fn reveal_path(
    app: tauri::AppHandle,
    state: State<AppState>,
    path: String,
) -> Result<(), String> {
    let root = state
        .root
        .canonicalize()
        .map_err(|e| format!("数据目录不可用: {e}"))?;
    let p = std::path::Path::new(&path)
        .canonicalize()
        .map_err(|e| format!("路径不可用: {e}"))?;
    if !p.starts_with(&root) {
        return Err("路径不在数据目录范围内".into());
    }
    fsutil::reveal(&app, &p)
}

/// Import a local modpack (.mrpack / CurseForge zip): creates an instance
/// with the pack's Minecraft version + loader, then installs it in the
/// background (downloads the pack's mods, applies overrides, installs the
/// vanilla game + loader, marks the instance installed).
#[tauri::command]
pub async fn import_modpack(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    file_path: String,
) -> Result<Instance, String> {
    let path = std::path::PathBuf::from(&file_path);
    if !path.exists() {
        return Err("文件不存在".into());
    }
    // 建实例 + 提取包内图标（快速，同步完成，好让前端立刻拿到实例 id）
    let (instance, _source) = crate::modpack::prepare_pack(
        state.inner(),
        crate::modpack::PackPrepareSpec {
            pack_path: path.clone(),
            icon_fallback_url: None,
        },
        None,
    )
    .await?;

    // 完整安装（下载内容 → 登记 → 解压 overrides → 安装游戏本体 → 标记已安装）
    // 在后台执行：本地整合包动辄数百个文件 + 游戏本体，不能阻塞前端拿实例 id。
    // 进度与成败都通过 install://progress 事件进下载中心。
    let app2 = app.clone();
    let iid = instance.id.clone();
    tauri::async_runtime::spawn(async move {
        let state = app2.state::<crate::state::AppState>();
        let task_id = state.next_task_id();
        let result: Result<(), String> = async {
            let inst = crate::instances::get_instance(&state, &iid)?;
            crate::modpack::install_local_pack(&app2, &state, task_id, &inst, &path).await
        }
        .await;
        if let Err(e) = result {
            crate::util::log_line(&format!("[import_modpack] 安装失败: {e}"));
            let _ = app2.emit(
                "import://failed",
                serde_json::json!({ "instanceId": iid, "error": e }),
            );
        }
    });

    Ok(instance)
}

/// 把用户选择的图片复制到 `state.root/<dir>/` 下（uuid 命名），返回绝对路径。
/// `image_exts` 为允许的扩展名，`err_prefix` 用于拼接复制失败的错误信息。
fn import_image_into(
    state: &AppState,
    source_path: &str,
    dir_name: &str,
    image_exts: &[&str],
    err_prefix: &str,
) -> Result<String, String> {
    let source = std::path::Path::new(source_path);
    let ext = source
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "png".into());
    if !image_exts.contains(&ext.as_str()) {
        return Err("不支持的图片格式".into());
    }
    let dir = state.root.join(dir_name);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
    std::fs::copy(source, &dest).map_err(|e| format!("{err_prefix}失败: {e}"))?;
    Ok(dest.to_string_lossy().to_string())
}

/// Copy an image file into the launcher icons dir; returns the absolute path.
#[tauri::command]
pub fn import_instance_image(
    state: State<AppState>,
    source_path: String,
) -> Result<String, String> {
    import_image_into(&state, &source_path, "icons", &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"], "复制图片")
}

/// Copy a user-selected image into the launcher backgrounds dir; returns the absolute path.
#[tauri::command]
pub fn import_background_image(
    state: State<AppState>,
    source_path: String,
) -> Result<String, String> {
    import_image_into(&state, &source_path, "backgrounds", &["png", "jpg", "jpeg", "gif", "webp", "bmp"], "复制背景图片")
}

/// Scan a `.minecraft` folder. Returns immediately; the actual work is streamed
/// to the frontend through events so the UI renders progressively:
///   - `import://scan-version`   { id, inherits_base, size_bytes }  one per version
///   - `import://scan-progress`  { import_files, import_bytes }     throttled, live
///   - `import://scan-progress`  { ..., download_files, download_bytes, assets_known, done }
///     sent once at the end with the download estimate.
#[tauri::command]
pub async fn scan_minecraft_import(
    app: tauri::AppHandle,
    _state: State<'_, AppState>,
    source: String,
) -> Result<(), String> {
    let src = std::path::PathBuf::from(&source);
    crate::instances::scan_minecraft_import(&src)?;

    let app2 = app.clone();
    let src2 = src.clone();
    tauri::async_runtime::spawn(async move {
        let src = src2;

        // ---- Phase 1: enumerate versions only (fast, reads each versions/<id>/<id>.json).
        //      The heavy user-data walk is DEFERRED until the user picks versions
        //      (see `estimate_import`), so we never thrash the disk up-front. ----
        let app_versions = app2.clone();
        let src_versions = src.clone();
        tokio::task::spawn_blocking(move || {
            let app = app_versions;
            crate::instances::for_each_version(&src_versions, |v| {
                let _ = app.emit(
                    "import://scan-version",
                    serde_json::json!({
                        "id": v.id,
                        "raw_id": v.raw_id,
                        "inherits_base": v.inherits_base,
                        "loader": v.loader,
                        "loader_version": v.loader_version,
                        "size_bytes": v.size_bytes
                    }),
                );
            });
        })
        .await
        .ok();

        // Signal the version list is complete. Import size is filled in later by
        // `estimate_import` once the user makes a selection.
        let _ = app2.emit(
            "import://scan-progress",
            serde_json::json!({
                "import_files": 0u64,
                "import_bytes": 0u64,
                "done": true
            }),
        );
    });

    Ok(())
}

/// Re-compute the download-size estimate for a specific MC version (e.g. when
/// the user switches the selected version in the picker). Fast: network only.
#[tauri::command]
pub async fn estimate_download(
    state: State<'_, AppState>,
    mc_version: String,
) -> Result<crate::instances::MinecraftDownloadEstimate, String> {
    Ok(crate::instances::estimate_download(&state, &mc_version).await)
}

/// Migration-size estimate for the user's current selection. Runs only after the
/// user has chosen versions (contrast with the old up-front full-folder walk),
/// and counts the shared user-data dirs (copied once per created instance) plus
/// each selected version folder.
#[tauri::command]
pub async fn estimate_import(
    source: String,
    raw_ids: Vec<String>,
) -> Result<crate::instances::ImportSizeEstimate, String> {
    let src = std::path::PathBuf::from(source);
    let res = tokio::task::spawn_blocking(move || {
        crate::instances::estimate_import_size(&src, &raw_ids)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(res)
}

/// Import an existing `.minecraft` folder, creating one instance per selected
/// version. `raw_ids` / `loaders` / `loader_versions` are parallel arrays
/// aligned by index (the loader is auto-detected per version by the UI).
/// `raw_ids` are the literal folder names under `versions/`; `mc_versions` are
/// the resolved display/install versions (vanilla base for modded profiles).
#[tauri::command]
pub async fn import_minecraft_folder(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    source: String,
    name: String,
    raw_ids: Vec<String>,
    mc_versions: Vec<String>,
    loaders: Vec<String>,
    loader_versions: Vec<Option<String>>,
    mode: String,
) -> Result<Vec<crate::models::InstallPlan>, String> {
    let mode = if mode == "symlink" {
        crate::instances::ImportMode::Symlink
    } else {
        crate::instances::ImportMode::Copy
    };
    crate::instances::import_minecraft_folder(
        app,
        &state,
        std::path::PathBuf::from(source),
        name,
        raw_ids,
        mc_versions,
        loaders,
        loader_versions,
        mode,
    )
    .await
}

