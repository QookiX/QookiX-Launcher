use crate::download::{download_many, DownloadItem};
use crate::mcmeta;
use crate::models::*;
use crate::state::AppState;
use crate::task_events::InstallProgress;
use crate::archive::extract_zip;
use crate::maven::sort_mc_versions;
use crate::util::rules_allow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tauri::{Emitter, Manager};
use tokio::time::timeout;

/// Entry point: install (or repair) the game files for an instance.
/// 安装任务上下文：统一负责进度事件与「收尾」。
///
/// 谁开任务谁负责结束——作用域结束时若没有显式 finish，`Drop` 会自动补发
/// 一条 `done`（标记失败），这样提前 return、`?` 传播、甚至 panic 都不会
/// 在下载中心留下永远「进行中」的僵尸任务。
pub struct TaskCtx<'a, R: tauri::Runtime> {
    app: &'a tauri::AppHandle<R>,
    instance: &'a Instance,
    source: &'a str,
    pub id: u64,
    closed: bool,
}

impl<'a, R: tauri::Runtime> TaskCtx<'a, R> {
    /// 新建任务（分配新的 task id）
    pub fn new(
        app: &'a tauri::AppHandle<R>,
        instance: &'a Instance,
        source: &'a str,
        id: u64,
    ) -> Self {
        Self { app, instance, source, id, closed: false }
    }

    pub fn emit(&self, stage: &str, message: &str, done: usize, total: usize) {
        emit_progress(self.app, self.id, stage, message, done, total, self.instance, self.source);
    }

    /// 正常结束（成功）
    pub fn finish_ok(&mut self, message: &str) {
        self.emit("done", message, 1, 1);
        self.closed = true;
    }

    /// 结束（失败）：显式发一条 ok=false 的 done
    pub fn finish_err(&mut self, message: &str) {
        let payload = done_event_payload(self.id, self.instance, self.source, false, message);
        let _ = self.app.emit("install://progress", payload);
        self.closed = true;
    }
}

impl<R: tauri::Runtime> Drop for TaskCtx<'_, R> {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        // 未显式收尾（提前 return / 出错传播）——补一条失败 done，避免僵尸卡片
        let payload =
            done_event_payload(self.id, self.instance, self.source, false, "任务未正常结束");
        let _ = self.app.emit("install://progress", payload);
    }
}

/// 构造任务收尾（`stage = "done"`）的事件载荷。
/// 抽成纯函数：收尾语义（成功/失败/中断）在这里集中定义，且可被单测锁定。
fn done_event_payload<'a>(
    task_id: u64,
    instance: &'a Instance,
    source: &'a str,
    ok: bool,
    message: &'a str,
) -> InstallProgress<'a> {
    let completed = if ok { 1 } else { 0 };
    InstallProgress {
        task_id,
        stage: "done",
        message,
        done: completed,
        total: completed,
        instance_id: &instance.id,
        instance_name: &instance.name,
        source,
        cancellable: None,
        ok: (!ok).then_some(false),
    }
}

pub async fn install_game(
    app: tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    parent: Option<&tokio_util::sync::CancellationToken>,
) -> Result<InstallPlan, String> {
    let source = format!(
        "游戏安装 {} {}",
        instance.mc_version,
        if instance.loader == LoaderType::Vanilla { "" } else { instance.loader.as_str() }
    );
    let task_id = state.next_task_id();
    let _lease = state.jobs.register_install(task_id, &instance.id, parent)?;
    let mut ctx = TaskCtx::new(&app, instance, &source, task_id);
    let result = install_game_for_task(&app, state, instance, task_id, &source).await;
    match &result {
        Ok(_) => ctx.finish_ok("游戏文件就绪"),
        Err(e) => ctx.finish_err(&format!("游戏安装失败：{e}")),
    }
    result
}

pub(crate) async fn install_game_for_task(
    app: &tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    task_id: u64,
    source: &str,
) -> Result<InstallPlan, String> {
    let cancel = state.jobs.install_token(task_id);
    if cancel.is_cancelled() {
        return Err("安装已取消".into());
    }
    let plan = install_game_inner(app, state, instance, task_id, source).await?;
    if cancel.is_cancelled() {
        return Err("安装已取消".into());
    }
    crate::instances::mark_installed(state, &instance.id)?;
    Ok(plan)
}

async fn install_game_inner(
    app: &tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    task_id: u64,
    source: &str,
) -> Result<InstallPlan, String> {
    emit_progress(&app, task_id, "manifest", "获取 Minecraft 版本信息…", 0, 0, instance, &source);

    let existing_json = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.json", instance.id));
    let existing_json_obj = std::fs::read_to_string(&existing_json)
        .ok()
        .and_then(|t| serde_json::from_str::<VersionJson>(&t).ok());
    // Forge/NeoForge：若对应 installer jar 不在预期路径，旧 json 不能复用——
    // 必须重跑 forge_patch 下载 installer 并重新生成版本 json，否则后续 processors
    // 因 installer 缺失被跳过，client jar 不到位，启动报 ClassNotFoundException。
    // 典型触发场景：修复 neoforge_full_ver 归一化后，旧实例的 installer 仍躺在
    // 旧路径，新路径下不存在。
    // Forge/NeoForge：提前解析加载器版本（loader_version 为空时取最新），
    // need_repatch 检查与 processors 路径必须用同一 full_ver，否则 installer
    // 文件名不一致 → processors 被跳过 → patched client jar 缺失。
    let loader_ver = if matches!(instance.loader, LoaderType::Forge | LoaderType::NeoForge) {
        Some(resolve_loader_version(state, instance).await?)
    } else {
        None
    };
    let loader_full = loader_ver.as_deref().map(|v| loader_full_ver(instance, v));

    let need_repatch = if let Some(full_ver) = loader_full.as_deref() {
        let tool_name = if instance.loader == LoaderType::NeoForge { "neoforge" } else { "forge" };
        let installer_path =
            state.root.join("runtimes").join(format!("{tool_name}-{full_ver}-installer.jar"));
        // installer 不存在 → 重跑；
        // 或旧 json 缺 classpath 参数（旧版 forge_patch 不合并 vanilla arguments）→ 重跑。
        !installer_path.exists()
            || existing_json_obj.as_ref().map_or(false, |j| !version_json_has_classpath(j))
    } else {
        false
    };
    let patched = match (existing_json_obj, need_repatch) {
        (Some(json), false) => json,
        _ => {
            let vanilla = mcmeta::fetch_version_json(state, &instance.mc_version).await?;
            let patched = patch_version(&app, state, &vanilla, instance, task_id, &source).await?;
            mcmeta::cache_version_json(state, &patched).await?;
            patched
        }
    };

    // ---- client jar ----
    emit_progress(&app, task_id, "client", "下载游戏客户端…", 0, 0, instance, &source);
    let mut items: Vec<DownloadItem> = Vec::new();
    let client_jar_path = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.jar", instance.id));
    if let Some(client) = &patched.downloads.client {
        items.push(DownloadItem {
            url: crate::mirror::client_jar_url(state, &client.url, &instance.mc_version),
            dest: client_jar_path.clone(),
            sha1: Some(client.sha1.clone()),
            sha512: None,
            size: Some(client.size),
            label: format!("{}.jar", instance.id),
        });
    }
    if !items.is_empty() {
        download_many(app.clone(), state, task_id, "client", items).await?;
    }

    // 原版客户端就位后执行 Forge/NeoForge 的客户端处理器。
    if let Some(full_ver) = &loader_full {
        let tool_name = if instance.loader == LoaderType::NeoForge { "neoforge" } else { "forge" };
        let installer_path =
            state.root.join("runtimes").join(format!("{tool_name}-{full_ver}-installer.jar"));
        emit_progress(app, task_id, "forge-install", "正在安装加载器…", 0, 0, instance, source);
        let profile_bytes = crate::archive::read_zip_entry(&installer_path, "install_profile.json")
            .map_err(|e| format!("读取 {tool_name} 安装配置失败: {e}"))?;
        let profile = serde_json::from_slice(&profile_bytes)
            .map_err(|e| format!("解析 {tool_name} 安装配置失败: {e}"))?;
        run_forge_processors(app, state, instance, &patched, &installer_path, &profile, task_id, source)
            .await
            .map_err(|e| format!("{tool_name} 安装处理器失败: {e}"))?;
        if let Some(missing) = version_json_missing_local_lib(&patched, &crate::paths::libraries_dir(state)) {
            return Err(format!("{tool_name} 安装缺少必需的本地库: {missing}"));
        }
        emit_progress(app, task_id, "forge-install", "加载器安装完成", 1, 1, instance, source);
    }

    // ---- libraries + natives ----
    let features = HashMap::new();
    let mut lib_items: Vec<DownloadItem> = Vec::new();
    let mut native_jars: Vec<(PathBuf, Vec<String>)> = Vec::new(); // (jar path, exclude)
    for lib in &patched.libraries {
        if !rules_allow(lib.rules.as_deref().unwrap_or(&[]), &features) {
            continue;
        }
        // Mojang 官方仓库从未上传这些库的 natives（1.7.x Twitch 集成遗留），
        // 下载必然 404；HMCL/PCL 同样跳过。主 jar 仍正常下载并进入 classpath。
        if lib.name.starts_with("tv.twitch:") {
            continue;
        }
        if crate::install::is_native_entry(lib) {
            // this library carries native binaries (old style: `natives` field +
            // classifiers map; modern style: separate `...:natives-<os>` entries).
            // NOTE: 4-part names with other classifiers (e.g. `:unsafe`) are
            // regular classpath jars and must NOT land in this branch.
            let name_has_classifier = lib.name.split(':').count() > 3;
            if let Some(classifier) = platform_native_classifier(lib) {
                let dl = lib.downloads.as_ref();
                // 部分 json 的 classifiers key 自带 ${arch} 占位符，同时用原始串查一次
                let raw_classifier = lib
                    .natives
                    .as_ref()
                    .and_then(|n| n.get(os_native()))
                    .cloned();
                let meta = dl
                    .and_then(|d| d.classifiers.as_ref())
                    .and_then(|c| {
                        c.get(&classifier).cloned().or_else(|| {
                            raw_classifier
                                .as_ref()
                                .and_then(|rc| c.get(rc).cloned())
                        })
                    })
                    .or_else(|| dl.and_then(|d| d.artifact.clone()));
                // 老式版本 json（1.12 前后的 Forge versionInfo 等）没有 downloads
                // 元数据，只有 maven 仓库基址 `url` + 坐标——按 classifier 拼出
                // 真实下载地址，否则 natives 条目被整段丢弃，启动报
                // 「缺少 natives 目录」。
                let has_meta = meta.is_some();
                let file = match meta {
                    Some(f) => f,
                    None => {
                        let base = lib.url.clone().unwrap_or_else(|| "https://libraries.minecraft.net/".into());
                        let cls_name = format!("{}:{}", lib.name, classifier);
                        let Some(rel) = crate::models::maven_to_path(&cls_name) else { continue };
                        DownloadFile {
                            url: format!("{}/{}", base.trim_end_matches('/'), rel.to_string_lossy().replace('\\', "/")),
                            sha1: String::new(),
                            size: 0,
                            path: None,
                        }
                    }
                };
                let dest = if name_has_classifier {
                    libraries_path(state, &lib.name, None)
                } else {
                    libraries_path(state, &lib.name, Some(&classifier))
                };
                lib_items.push(DownloadItem {
                    url: file.url.clone(),
                    dest: dest.clone(),
                    sha1: if has_meta && !file.sha1.is_empty() { Some(file.sha1.clone()) } else { None },
                    sha512: None,
                    size: if has_meta && file.size > 0 { Some(file.size) } else { None },
                    label: format!("{} ({})", lib.name, classifier),
                });
                let exclude = lib.extract.as_ref().map(|e| e.exclude.clone()).unwrap_or_default();
                native_jars.push((dest, exclude));
            }
            // old-style native library: the main artifact still goes on the classpath
            if !name_has_classifier {
                let main = lib
                    .downloads
                    .as_ref()
                    .and_then(|d| d.artifact.as_ref())
                    .cloned()
                    .or_else(|| {
                        // 老式 json：主构件同样只有 url 基址 + 坐标
                        lib.url.clone().map(|base| {
                            let rel = crate::models::maven_to_path(&lib.name);
                            DownloadFile {
                                url: match rel {
                                    Some(rel) => format!(
                                        "{}/{}",
                                        base.trim_end_matches('/'),
                                        rel.to_string_lossy().replace('\\', "/")
                                    ),
                                    None => String::new(),
                                },
                                sha1: String::new(),
                                size: 0,
                                path: None,
                            }
                        })
                    })
                    .filter(|f| !f.url.is_empty());
                if let Some(dl) = main {
                    let dest = libraries_path(state, &lib.name, None);
                    // 已存在（processor 产物 / installer 内嵌解压产物）就不重复下载
                    if !dest.exists() {
                        lib_items.push(DownloadItem {
                            url: dl.url.clone(),
                            dest,
                            sha1: if dl.sha1.is_empty() { None } else { Some(dl.sha1) },
                            sha512: None,
                            size: if dl.size > 0 { Some(dl.size) } else { None },
                            label: lib.name.clone(),
                        });
                    }
                }
            }
            continue;
        }
        if let Some(dl) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
            let dest = libraries_path(state, &lib.name, None);
            // 同上：老式安装器的 forge 本体条目的 url 往往为空（产物由本地生成），
            // 不该去请求。
            if dl.url.trim().is_empty() {
                continue;
            }
            // 已存在**且结构完整**才跳过：被截断/写坏的 jar 重装时必须重下，
            // 否则「重新安装游戏」永远补不上缺失的类（表现为模组启动时崩溃）。
            // 这里只做 zip 结构校验，不比对 sha1/size —— Forge/NeoForge 的
            // processor 产物路径相同但内容与 maven 原件不同。
            if dest.exists() && crate::archive::zip_readable(&dest) {
                continue;
            }
            lib_items.push(DownloadItem {
                url: dl.url.clone(),
                dest,
                sha1: Some(dl.sha1.clone()),
                sha512: None,
                size: Some(dl.size),
                label: lib.name.clone(),
            });
        } else if let Some(url) = &lib.url {
            if let Some(rel) = crate::models::maven_to_path(&lib.name) {
                let dest = crate::paths::libraries_dir(state).join(&rel);
                // 无 sha1 校验的条目（如 processors 生成的 forge client jar）：
                // 文件已存在则跳过，避免覆盖本地产物或重复下载
                if dest.exists() {
                    continue;
                }
                let file_url = format!("{}/{}", url.trim_end_matches('/'), rel.to_string_lossy().replace('\\', "/"));
                lib_items.push(DownloadItem {
                    url: file_url,
                    dest,
                    sha1: None,
                    sha512: None,
                    size: None,
                    label: lib.name.clone(),
                });
            }
        }
    }
    if !lib_items.is_empty() {
        emit_progress(&app, task_id, "libraries", "下载依赖库…", 0, lib_items.len(), instance, &source);
        download_many(app.clone(), state, task_id, "libraries", lib_items).await?;
    }

    // ---- natives extraction ----
    if !native_jars.is_empty() {
        emit_progress(&app, task_id, "natives", "解压运行库 (natives)…", 0, native_jars.len(), instance, &source);
        let natives_dir = state.instances_dir().join(&instance.id).join("natives");
        let jars = native_jars.clone();
        let target = natives_dir.clone();
        // 解压与目录替换都放到阻塞线程池；全部成功后才整体切换，避免中途失败留下空目录。
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let parent = target.parent().ok_or("natives 目录缺少父目录")?;
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let staging = parent.join(format!(".natives-stage-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            for (jar, exclude) in &jars {
                if !jar.exists() {
                    continue;
                }
                let mut skip: Vec<&str> = vec!["META-INF/"];
                skip.extend(exclude.iter().map(|s| s.as_str()));
                extract_zip(jar, &staging, &skip)
                    .map_err(|e| format!("解压 natives 失败: {e}"))?;
            }
            flatten_natives(&staging);
            let backup = parent.join(format!(".natives-old-{}", uuid::Uuid::new_v4().simple()));
            if target.exists() {
                std::fs::rename(&target, &backup).map_err(|e| format!("暂存旧 natives 失败: {e}"))?;
            }
            if let Err(e) = std::fs::rename(&staging, &target) {
                if backup.exists() {
                    let _ = std::fs::rename(&backup, &target);
                }
                let _ = std::fs::remove_dir_all(&staging);
                return Err(format!("提交 natives 失败: {e}"));
            }
            let _ = std::fs::remove_dir_all(&backup);
            Ok(())
        })
        .await
        .map_err(|e| format!("natives 解压任务失败: {e}"))??;
        emit_progress(&app, task_id, "natives", "解压运行库 (natives)…", native_jars.len(), native_jars.len(), instance, &source);
    }

    // ---- assets ----
    if let Some(index) = &patched.asset_index {
        emit_progress(&app, task_id, "assets", "下载资源文件…", 0, 0, instance, &source);
        let index_path = crate::paths::assets_indexes_dir(state).join(format!("{}.json", index.id));
        if !index_path.exists() {
            let item = DownloadItem {
                url: index.url.clone(),
                dest: index_path.clone(),
                sha1: Some(index.sha1.clone()),
                sha512: None,
                size: Some(index.size),
                label: format!("asset index {}", index.id),
            };
            download_many(app.clone(), state, task_id, "assets", vec![item]).await?;
        }
        let index_text = std::fs::read_to_string(&index_path).map_err(|e| e.to_string())?;
        let asset_index: AssetIndexFile = serde_json::from_str(&index_text).map_err(|e| e.to_string())?;
        let mut asset_items: Vec<DownloadItem> = Vec::new();
        for (name, obj) in &asset_index.objects {
            // 资源索引来自远端，哈希字段必须先按 SHA-1 格式校验再切片，
            // 否则短串会在 ASCII 边界上 panic，非十六进制内容也会拼出错误路径。
            if obj.hash.len() != 40 || !obj.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let dest = crate::paths::assets_objects_dir(state)
                .join(&obj.hash[0..2])
                .join(&obj.hash);
            if dest.exists() && std::fs::metadata(&dest).map(|m| m.len() == obj.size).unwrap_or(false) {
                continue;
            }
            asset_items.push(DownloadItem {
                url: crate::mirror::asset_url(state, &obj.hash),
                dest,
                sha1: Some(obj.hash.clone()),
                sha512: None,
                size: Some(obj.size),
                label: name.clone(),
            });
        }
        if !asset_items.is_empty() {
            // 资源对象（音效/贴图等）缺失不影响游戏启动，失败时降级为警告
            // 而不是让整个安装报失败；缺的文件下次安装时会按 dest 存在性补齐。
            if let Err(e) = download_many(app.clone(), state, task_id, "assets", asset_items).await {
                if state.jobs.install_token(task_id).is_cancelled() {
                    return Err("下载已取消".into());
                }
                crate::util::log_line(&format!(
                    "[install] 部分资源文件下载失败（不影响游戏启动，重新安装可补齐）: {e}"
                ));
            }
        }
    }

    // ---- logging config ----
    if let Some(logging) = &patched.logging {
        if let Some(client) = &logging.client {
            emit_progress(&app, task_id, "logging", "下载日志配置…", 0, 0, instance, &source);
            let dest = crate::paths::resolve_version_dir(state, &instance.id).join("log4j2.xml");
            if !dest.exists() {
                let item = DownloadItem {
                    url: client.file.url.clone(),
                    dest,
                    sha1: Some(client.file.sha1.clone()),
                    sha512: None,
                    size: Some(client.file.size),
                    label: "log4j2.xml".into(),
                };
                download_many(app.clone(), state, task_id, "logging", vec![item]).await?;
            }
        }
    }

    let total = state
        .instances_dir()
        .join(&instance.id)
        .read_dir()
        .map(|d| d.count())
        .unwrap_or(0);
    // create standard game folders so the instance detail tabs show up
    for sub in ["mods", "shaderpacks", "resourcepacks", "saves", "screenshots", "config"] {
        let dir = state.instances_dir().join(&instance.id).join(sub);
        crate::fsutil::fs_best_effort("create_dir_all", &dir, std::fs::create_dir_all(&dir));
    }
    let plan = InstallPlan {
        instance_id: instance.id.clone(),
        total_bytes: 0,
        file_count: total.max(1),
        symlink_fallback: false,
    };
    Ok(plan)
}

fn os_native() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "osx",
        "linux" => "linux",
        _ => "unknown",
    }
}

/// `${arch}` 占位符对应的位数词（老版本 json 的 natives classifier 用）。
fn arch_word() -> &'static str {
    if std::env::consts::ARCH == "x86" { "32" } else { "64" }
}

/// Which natives classifier this platform needs for the given library
/// (old style: from the `natives` map; modern style: from a
/// `...:natives-<os>` name segment). `${arch}` 占位符已替换为实际位数。
pub fn platform_native_classifier(lib: &Library) -> Option<String> {
    let os = os_native();
    let arch = std::env::consts::ARCH;
    if let Some(natives) = &lib.natives {
        return natives
            .get(os)
            .cloned()
            .map(|c| c.replace("${arch}", arch_word()));
    }
    let seg = lib.name.split(':').nth(3)?;
    if !seg.starts_with("natives-") {
        return None;
    }
    let bases: Vec<String> = if os == "osx" {
        vec!["natives-osx".to_string(), "natives-macos".to_string()]
    } else {
        vec![format!("natives-{os}")]
    };
    for b in &bases {
        if seg == b {
            return Some(seg.to_string());
        }
    }
    if arch != "x86_64" {
        for b in &bases {
            let candidate = format!("{b}-{arch}");
            if seg == candidate {
                return Some(seg.to_string());
            }
        }
    }
    None
}

/// True when the library carries platform natives (either style).
pub fn is_native_entry(lib: &Library) -> bool {
    if lib.natives.is_some() {
        return true;
    }
    lib.name
        .split(':')
        .nth(3)
        .map(|s| s.starts_with("natives-"))
        .unwrap_or(false)
}

/// Local library path under `libraries/` with optional classifier suffix.
fn libraries_path(state: &AppState, name: &str, classifier: Option<&str>) -> PathBuf {
    if let Some(rel) = crate::models::maven_to_path(name) {
        let mut p = rel;
        if let Some(c) = classifier {
            // classifier 拼进文件名，拒绝含路径分隔符的值，防穿越；合法值行为不变
            if !c.contains('/') && !c.contains('\\') {
                // replace `-version.jar` with `-version-classifier.jar`
                let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
                let ext = p.extension().unwrap_or_default().to_string_lossy().to_string();
                if let Some(dash) = stem.rfind('-') {
                    let base = &stem[..dash];
                    p.set_file_name(format!("{base}-{c}.{ext}"));
                }
            }
        }
        crate::paths::libraries_dir(state).join(p)
    } else {
        crate::paths::libraries_dir(state).join(name.replace(':', "-"))
    }
}

// ---------------------------------------------------------------------------
/// 把 natives 目录深层子目录里的 dll 复制到根目录。
/// Mojang 2023+ 重打包的 natives jar（如 1.20.1 的 lwjgl-3.3.1-natives-windows）
/// 内部结构是 `windows/x64/org/lwjgl/lwjgl.dll` 这种深层路径，解压保留相对
/// 路径后 `-Djava.library.path`（指向 natives 根）找不到 dll，启动报
/// 「Failed to locate library: lwjgl.dll」。拍平后各版本加载逻辑都能命中。
fn flatten_natives(dir: &std::path::Path) {
    fn walk(src: &std::path::Path, root: &std::path::Path) {
        let Ok(rd) = std::fs::read_dir(src) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root);
            } else if p.extension().map(|x| x == "dll").unwrap_or(false) {
                if let Some(name) = p.file_name() {
                    let target = root.join(name);
                    if !target.exists() {
                        let _ = std::fs::copy(&p, &target);
                    }
                }
            }
        }
    }
    walk(dir, dir);
}

// Loader patching
// ---------------------------------------------------------------------------

/// Produce the final version JSON used to launch this instance.
pub(crate) async fn patch_version(
    app: &tauri::AppHandle,
    state: &AppState,
    vanilla: &VersionJson,
    instance: &Instance,
    task_id: u64,
    source: &str,
) -> Result<VersionJson, String> {
    let mut patched = vanilla.clone();
    match instance.loader {
        LoaderType::Vanilla => {}
        LoaderType::Fabric => {
            patched = fabric_patch(state, vanilla, instance).await?;
        }
        LoaderType::Quilt => {
            patched = quilt_patch(state, vanilla, instance).await?;
        }
        LoaderType::Forge => {
            patched = forge_patch(app, state, vanilla, instance, false, task_id, source).await?;
        }
        LoaderType::NeoForge => {
            patched = forge_patch(app, state, vanilla, instance, true, task_id, source).await?;
        }
    }
    patched.id = instance.id.clone();
    normalize_natives_args(&mut patched);
    Ok(patched)
}

/// Modern versions point the natives-related JVM args at subdirectories
/// (`${natives_directory}/java` etc.). Point them all at the natives dir
/// itself — like PCL does — so java.library.path actually contains the DLLs
/// and LWJGL's classpath extraction lands in the same place.
pub(crate) fn normalize_natives_args(json: &mut VersionJson) {
    let Some(args) = &mut json.arguments else { return };
    let Some(jvm) = &mut args.jvm else { return };
    for av in jvm.iter_mut() {
        let targets: Vec<&mut String> = match av {
            ArgumentValue::Str(s) => vec![s],
            ArgumentValue::Rule(r) => match &mut r.value {
                ArgumentValueInner::Str(s) => vec![s],
                ArgumentValueInner::List(l) => l.iter_mut().collect(),
            },
        };
        for s in targets {
            for (prop, sub) in [
                ("java.library.path", "java"),
                ("jna.tmpdir", "jna"),
                ("org.lwjgl.system.SharedLibraryExtractPath", "lwjgl"),
                ("io.netty.native.workdir", "netty"),
            ] {
                let prefix = format!("-D{prop}=${{natives_directory}}/");
                if let Some(rest) = s.strip_prefix(&prefix) {
                    if rest == sub {
                        *s = format!("-D{prop}=${{natives_directory}}");
                    }
                }
            }
        }
    }
}

pub(crate) async fn fabric_patch(
    state: &AppState,
    vanilla: &VersionJson,
    instance: &Instance,
) -> Result<VersionJson, String> {
    let loader_ver = match &instance.loader_version {
        Some(v) if !v.is_empty() => v.clone(),
        Some(_) | None => {
            let base = crate::mirror::rewrite(state, "https://meta.fabricmc.net/v2/versions/loader");
            latest_stable_loader(state, &base, &instance.mc_version).await?
        }
    };
    let url = crate::mirror::rewrite(
        state,
        &format!(
            "https://meta.fabricmc.net/v2/versions/loader/{}/{}",
            instance.mc_version, loader_ver
        ),
    );
    let meta: LoaderMetaEntry = crate::download::get_json(&state.client, &url).await?;
    let mut patched = vanilla.clone();
    patched.main_class = Some(meta.launcher_meta.main_class.clone().unwrap_or_else(|| "net.fabricmc.loader.impl.launch.knot.KnotClient".into()));
    let mut libs: Vec<Library> = Vec::new();
    if let Some(lm) = &meta.launcher_meta.libraries {
        for (_, list) in lm {
            for ml in list {
                libs.push(meta_library_to_library(ml));
            }
        }
    }
    // loader + intermediary must come first
    let mut ordered = vec![
        Library {
            name: format!("net.fabricmc:fabric-loader:{}", meta.loader.version),
            url: Some("https://maven.fabricmc.net/".into()),
            downloads: None,
            rules: None,
            natives: None,
            extract: None,
        },
        Library {
            name: format!("net.fabricmc:intermediary:{}", meta.intermediary.version),
            url: Some("https://maven.fabricmc.net/".into()),
            downloads: None,
            rules: None,
            natives: None,
            extract: None,
        },
    ];
    ordered.extend(libs);
    ordered.extend(vanilla.libraries.clone());
    dedupe_libraries(&mut ordered);
    patched.libraries = ordered;
    Ok(patched)
}

/// Remove duplicate libraries (keep first occurrence per name + natives kind).
///
/// 注意：不能只按 maven name 去重！Mojang 对旧版本（≤1.18，LWJGL 3.2.x 时代）
/// 会把同一个坐标列两条——一条是普通 classpath 构件，另一条带 `natives` 和
/// `extract` 字段（用于 natives 的下载与解压）。两条语义不同、都必须保留；
/// 曾经按 name 去重把带 natives 的那条整段丢掉，导致 ≤1.18 的 Fabric/Quilt/
/// Forge 实例安装后没有 natives 目录，启动时报「缺少 natives 目录」。
fn dedupe_libraries(libs: &mut Vec<Library>) {
    let mut seen = std::collections::HashSet::new();
    libs.retain(|l| seen.insert((l.name.clone(), l.natives.is_some())));
}

async fn quilt_patch(
    state: &AppState,
    vanilla: &VersionJson,
    instance: &Instance,
) -> Result<VersionJson, String> {
    let loader_ver = match &instance.loader_version {
        Some(v) if !v.is_empty() => v.clone(),
        Some(_) | None => {
            latest_stable_loader(state, "https://meta.quiltmc.org/v3/versions/loader", &instance.mc_version).await?
        }
    };
    let url = format!(
        "https://meta.quiltmc.org/v3/versions/loader/{}/{}",
        instance.mc_version, loader_ver
    );
    let meta: LoaderMetaEntry = crate::download::get_json(&state.client, &url).await?;
    let mut patched = vanilla.clone();
    patched.main_class = Some(meta.launcher_meta.main_class.clone().unwrap_or_else(|| "org.quiltmc.loader.impl.launch.knot.KnotClient".into()));
    let mut libs: Vec<Library> = Vec::new();
    if let Some(lm) = &meta.launcher_meta.libraries {
        for (_, list) in lm {
            for ml in list {
                libs.push(meta_library_to_library(ml));
            }
        }
    }
    let mut ordered = vec![Library {
        name: format!("org.quiltmc:quilt-loader:{}", meta.loader.version),
        url: Some("https://maven.quiltmc.org/repository/release/".into()),
        downloads: None,
        rules: None,
        natives: None,
        extract: None,
    }];
    ordered.extend(libs);
    ordered.extend(vanilla.libraries.clone());
    dedupe_libraries(&mut ordered);
    patched.libraries = ordered;
    Ok(patched)
}

/// Forge / NeoForge: download the installer jar, extract `install_profile.json`,
/// use its `versionInfo` as the patched version JSON.
/// 执行新版 Forge 安装器的 processors 任务链：解压安装器 data/、下载工具库、
/// 逐条运行（mappings 合并 → jar 拆分 → 重命名 → binpatch），最终在 libraries
/// 目录生成打完补丁的 forge client jar。
async fn run_forge_processors(
    app: &tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    version_json: &VersionJson,
    installer_path: &std::path::Path,
    profile: &serde_json::Value,
    task_id: u64,
    source: &str,
) -> Result<(), String> {
    let Some(processors) = profile.get("processors") else {
        return Ok(());
    };
    let processors = processors.as_array().ok_or("processors 必须为数组")?;
    if processors.is_empty() {
        return Ok(());
    }
    let cancel = state.jobs.install_token(task_id);
    let java = tokio::select! {
        _ = cancel.cancelled() => return Err("安装已取消".into()),
        java = crate::launch::ensure_java(app, state, instance, version_json) => java?.path,
    };

    let work_dir = crate::paths::resolve_version_dir(state, &instance.id).join("forge_processors");
    std::fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;

    // 1. 解压安装器内 data/ 目录（binpatch、args 模板等）
    crate::archive::extract_zip_strip(installer_path, &work_dir.join("data"), "data/", &[])?;

    // 2. 下载 processors 的依赖库（仅供安装期 classpath 使用）
    if let Some(installer_libs) = profile.get("libraries").and_then(|v| v.as_array()) {
        let mut items: Vec<DownloadItem> = Vec::new();
        for lib in installer_libs {
            let Ok(l) = serde_json::from_value::<Library>(lib.clone()) else { continue };
            if let Some(dl) = l.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                if let Some(rel) = crate::models::maven_to_path(&l.name) {
                    items.push(DownloadItem {
                        url: dl.url.clone(),
                        dest: crate::paths::libraries_dir(state).join(&rel),
                        sha1: Some(dl.sha1.clone()),
                        sha512: None,
                        size: Some(dl.size),
                        label: l.name.clone(),
                    });
                }
            }
        }
        if !items.is_empty() {
            let total = items.len();
            emit_progress(app, task_id, "forge-processors", "下载 Forge 安装依赖…", 0, total, instance, source);
            download_many(app.clone(), state, task_id, "forge-processors", items).await?;
            emit_progress(app, task_id, "forge-processors", "Forge 安装依赖就绪", total, total, instance, source);
        }
    }

    // 3. 变量表：data[VAR].client；[maven 坐标] → libraries 路径；/data/x → 解压目录
    let libs_dir = crate::paths::libraries_dir(state);
    let data_val = profile.get("data").cloned().unwrap_or(serde_json::Value::Null);
    // install_profile.libraries 的实际下载条目（name 可能带 @ext 等后缀），
    // data 变量的 [坐标] 解析必须按条目真实 path 对齐，不能用坐标反推
    let mut installer_libs_parsed: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(installer_libs) = profile.get("libraries").and_then(|v| v.as_array()) {
        for lib in installer_libs {
            let Ok(l) = serde_json::from_value::<Library>(lib.clone()) else { continue };
            if let Some(dl) = l.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                if let Some(rel_path) = dl.path.as_deref() {
                    let dest = crate::paths::libraries_dir(state).join(rel_path).to_string_lossy().to_string();
                    installer_libs_parsed.insert(l.name.clone(), dest);
                }
            }
        }
    }
    let mc_jar = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.jar", instance.id));
    let data_value = |var: &str| -> Option<String> {
        let v = data_val.get(var)?.get("client")?.as_str()?.to_string();
        if let Some(coord) = v.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            // 优先按 install_profile 条目的真实下载路径匹配（含 @ 变体），
            // mcp_config 这类非 jar 构件的扩展名与坐标反推结果不同
            if let Some(p) = installer_libs_parsed.get(coord) {
                return Some(p.clone());
            }
            if let Some(p) = installer_libs_parsed.get(&format!("{coord}@jar")) {
                return Some(p.clone());
            }
            let coord_no_ext = coord.split('@').next().unwrap_or(coord);
            if let Some(p) = installer_libs_parsed.get(coord_no_ext) {
                return Some(p.clone());
            }
            let rel = crate::models::maven_to_path(coord_no_ext)?;
            Some(libs_dir.join(rel).to_string_lossy().to_string())
        } else if v.starts_with('/') {
            Some(work_dir.join(v.trim_start_matches('/')).to_string_lossy().to_string())
        } else if v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2 {
            Some(v[1..v.len() - 1].to_string())
        } else {
            Some(v)
        }
    };
    let instance_dir = state.instances_dir().join(&instance.id);
    let replace = |raw: &str| -> Result<String, String> {
        let mut s = raw.to_string();
        let mut i = 0;
        while let Some(st) = s[i..].find('{') {
            let abs = i + st;
            let Some(en_rel) = s[abs..].find('}') else { break };
            let en = abs + en_rel;
            let var = s[abs + 1..en].to_string();
            let val = match var.as_str() {
                "SIDE" => "client".to_string(),
                "ROOT" => instance_dir.to_string_lossy().to_string(),
                "INSTALLER" => installer_path.to_string_lossy().to_string(),
                "MINECRAFT_JAR" => mc_jar.to_string_lossy().to_string(),
                _ => data_value(&var).ok_or(format!("未知变量 {{{var}}}"))?,
            };
            s.replace_range(abs..=en, &val);
            i = abs + val.len();
        }
        // [maven artifact] → install_profile.libraries 对应条目的库文件路径
        let mut j = 0;
        while let Some(st) = s[j..].find('[') {
            let abs = j + st;
            let Some(en_rel) = s[abs..].find(']') else { break };
            let en = abs + en_rel;
            let coord = s[abs + 1..en].to_string();
            let val = installer_libs_parsed
                .get(&coord)
                .cloned()
                .or_else(|| {
                    let no_ext = coord.split('@').next().unwrap_or(&coord).to_string();
                    installer_libs_parsed.get(&no_ext).cloned()
                })
                .unwrap_or_else(|| {
                    crate::models::maven_to_path(&coord)
                        .map(|p| libs_dir.join(p).to_string_lossy().to_string())
                        .unwrap_or_else(|| coord.clone())
                });
            s.replace_range(abs..=en, &val);
            j = abs + val.len();
        }
        Ok(s)
    };

    // 4. 逐条执行客户端处理器
    let total = processors.len();
    for (i, proc_entry) in processors.iter().enumerate() {
        if let Some(sides) = proc_entry.get("sides").and_then(|v| v.as_array()) {
            if !sides.iter().any(|s| s.as_str() == Some("client")) {
                continue;
            }
        }
        let main_jar = proc_entry.get("jar").and_then(|v| v.as_str()).ok_or("processor 缺少 jar")?;
        let main_class = proc_entry.get("class").and_then(|v| v.as_str()).map(|s| s.to_string());
        let main_jar_path = libs_dir.join(maven_artifact_path(main_jar).ok_or("processor jar 坐标无效")?);
        let mut cp: Vec<String> = vec![main_jar_path.to_string_lossy().to_string()];
        if let Some(cls) = proc_entry.get("classpath").and_then(|v| v.as_array()) {
            for c in cls {
                if let Some(cn) = c.as_str() {
                    if let Some(rel) = maven_artifact_path(cn) {
                        cp.push(libs_dir.join(rel).to_string_lossy().to_string());
                    }
                }
            }
        }
        let mut cmd_args: Vec<String> = match &main_class {
            Some(cls) => vec![
                "-cp".into(),
                cp.join(if cfg!(windows) { ";" } else { ":" }),
                cls.clone(),
            ],
            None => {
                let mc = read_jar_main_class(&main_jar_path)?;
                vec![
                    "-cp".into(),
                    cp.join(if cfg!(windows) { ";" } else { ":" }),
                    mc,
                ]
            }
        };
        if let Some(args) = proc_entry.get("args").and_then(|v| v.as_array()) {
            for a in args {
                let raw = a.as_str().ok_or("processor 参数必须为字符串")?;
                cmd_args.push(replace(raw)?);
            }
        }
        emit_progress(app, task_id, "forge-processors", &format!("Forge 安装任务 {}/{}", i + 1, total), i + 1, total, instance, source);
        let processor_future = tokio::process::Command::new(&java)
            .args(&cmd_args)
            .current_dir(&work_dir)
            .kill_on_drop(true)
            .output();
        let result = tokio::select! {
            _ = cancel.cancelled() => return Err("安装已取消".into()),
            result = timeout(Duration::from_secs(300), processor_future) => result,
        };
        let output = match result {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(format!("运行 processor 失败: {e}")),
            Err(_) => return Err(format!("processor {main_jar} 执行超时（5 分钟）")),
        };
        if !output.status.success() {
            return Err(format!(
                "processor {main_jar} 执行失败: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        emit_progress(app, task_id, "forge-processors", &format!("Forge 安装任务 {}/{} 完成", i + 1, total), total, total, instance, source);
    }
    Ok(())
}

/// 读取 jar 的 MANIFEST.MF 中的 Main-Class 属性
fn read_jar_main_class(jar: &std::path::Path) -> Result<String, String> {
    let file = std::fs::File::open(jar).map_err(|e| format!("打开 {} 失败: {e}", jar.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut entry = archive
        .by_name("META-INF/MANIFEST.MF")
        .map_err(|e| format!("缺少 MANIFEST.MF: {e}"))?;
    let mut text = Vec::new();
    std::io::Read::read_to_end(&mut entry, &mut text).map_err(|e| e.to_string())?;
    for line in String::from_utf8_lossy(&text).lines() {
        if let Some(v) = line.strip_prefix("Main-Class: ") {
            return Ok(v.trim().to_string());
        }
        // MANIFEST 续行以空格开头
        if let Some(rest) = line.strip_prefix(' ') {
            let _ = rest;
        }
    }
    Err(format!("{} 的 MANIFEST 缺少 Main-Class", jar.display()))
}

/// maven 坐标 → 库文件路径，支持 `@ext` 后缀（如 mappings@txt）
fn maven_artifact_path(coord: &str) -> Option<PathBuf> {
    let (coord, ext) = match coord.split_once('@') {
        Some((c, e)) => (c, e),
        None => (coord, "jar"),
    };
    // ext 会拼进文件名（{stem}.{ext}），拒绝含路径分隔符的扩展名，防穿越
    if ext.contains('/') || ext.contains('\\') {
        return None;
    }
    let mut p = crate::models::maven_to_path(coord)?;
    let fname = p.file_name()?.to_string_lossy().to_string();
    let stem = fname.strip_suffix(".jar")?;
    p.set_file_name(format!("{stem}.{ext}"));
    Some(p)
}

/// NeoForge loader_version 归一化成 maven 坐标完整版本段。
/// 兼容两种来源：新建实例被截断的纯 build number "65"，
/// 以及 modpack 导入/已安装实例的完整版本号 "21.1.65"。
/// 检查版本 json 的 jvm 参数是否包含 `${classpath}` 占位符。
/// 旧版 forge_patch 不合并 vanilla 的 arguments.jvm，导致 NeoForge/Forge
/// 版本 json 丢失 `-cp ${classpath}`，Java 启动时没有 classpath。
/// legacy 版本（用 minecraftArguments 字符串）不检查，返回 true。
pub fn version_json_has_classpath(json: &VersionJson) -> bool {
    let Some(args) = &json.arguments else {
        return true;
    };
    let Some(jvm) = &args.jvm else {
        return true;
    };
    jvm.iter().any(|av| match av {
        ArgumentValue::Str(s) => s.contains("${classpath}"),
        ArgumentValue::Rule(r) => match &r.value {
            ArgumentValueInner::Str(s) => s.contains("${classpath}"),
            ArgumentValueInner::List(l) => l.iter().any(|s| s.contains("${classpath}")),
        },
    })
}

/// 检查版本 json 中 processor 生成的本地库（url 为 None 且无 downloads.artifact）
/// 是否存在于 libraries 目录。这些库（如 `minecraft-client-patched`）只能由
/// Forge/NeoForge installer 的 processors 链生成，不能从远程下载。如果缺失，
/// 说明 processors 未执行或执行不完整，需要重新运行 `install_game`。
///
/// 返回缺失的第一个库的 maven 坐标（用于日志提示），全部存在则返回 None。
pub fn version_json_missing_local_lib(json: &VersionJson, libs_dir: &std::path::Path) -> Option<String> {
    let features = HashMap::new();
    for lib in &json.libraries {
        if !rules_allow(lib.rules.as_deref().unwrap_or(&[]), &features) {
            continue;
        }
        let base = lib.url.as_deref();
        let artifact = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        if base.is_some_and(|url| !url.trim().is_empty())
            || artifact.is_some_and(|file| !file.url.trim().is_empty())
            || (artifact.is_none() && lib.natives.is_some())
        {
            continue;
        }
        if let Some(rel) = crate::models::maven_to_path(&lib.name) {
            let path = libs_dir.join(&rel);
            let usable = path.is_file()
                && (path.extension().and_then(|ext| ext.to_str()) != Some("jar")
                    || crate::archive::zip_readable(&path));
            if !usable {
                return Some(lib.name.clone());
            }
        }
    }
    None
}

fn neoforge_full_ver(mc_version: &str, loader_version: &str) -> String {
    if loader_version.contains('.') {
        loader_version.to_string()
    } else {
        let mc_prefix = mc_version.strip_prefix("1.").unwrap_or(mc_version);
        format!("{mc_prefix}.{loader_version}")
    }
}

/// 解析加载器版本：instance.loader_version 为空时自动取最新稳定版。
/// `install_game_inner`（need_repatch / processors 路径）与 `forge_patch`
/// 必须用同一逻辑，否则 installer 文件名不一致 → processors 被跳过。
async fn resolve_loader_version(state: &AppState, instance: &Instance) -> Result<String, String> {
    match instance.loader_version.clone() {
        Some(v) if !v.is_empty() => Ok(v),
        _ => {
            let vs = loader_versions(state, instance.loader, &instance.mc_version).await?;
            vs.into_iter().next().ok_or_else(|| "未找到可用的加载器版本".to_string())
        }
    }
}

/// Forge 的版本串规范化：`version` 可能是纯 build 号（`42.0.5`），也可能是
/// 完整版本名（`1.19.1-42.0.5`，promotions / API 直接给的形态，或用户从
/// 内容中心保存的值）。后者不能再拼 `mc-` 前缀，否则 maven 路径变成
/// `1.19.1-1.19.1-42.0.5` → 404。
fn forge_full_ver(mc_version: &str, version: &str) -> String {
    let prefix = format!("{mc_version}-");
    if version.starts_with(&prefix) {
        version.to_string()
    } else {
        format!("{prefix}{version}")
    }
}

/// 由加载器版本计算 installer 文件名里的 full_ver（与 forge_patch 一致）。
fn loader_full_ver(instance: &Instance, version: &str) -> String {
    if instance.loader == LoaderType::NeoForge {
        neoforge_full_ver(&instance.mc_version, version)
    } else {
        forge_full_ver(&instance.mc_version, version)
    }
}

async fn forge_patch(
    app: &tauri::AppHandle,
    state: &AppState,
    vanilla: &VersionJson,
    instance: &Instance,
    is_neoforge: bool,
    task_id: u64,
    source: &str,
) -> Result<VersionJson, String> {
    let version = resolve_loader_version(state, instance).await?;

    let (base_url, artifact, installer_name) = if is_neoforge {
        (
            "https://maven.neoforged.net/releases/",
            "net/neoforged/neoforge",
            "neoforge",
        )
    } else {
        (
            "https://maven.minecraftforge.net/",
            "net/minecraftforge/forge",
            "forge",
        )
    };
    // Forge / NeoForge 安装器走 maven 仓库，镜像站统一挂在 `/maven/` 下
    let base_url = crate::mirror::rewrite(state, base_url);
    let full_ver = if is_neoforge {
        neoforge_full_ver(&instance.mc_version, &version)
    } else {
        forge_full_ver(&instance.mc_version, &version)
    };
    let installer_url = format!("{base_url}{artifact}/{full_ver}/{installer_name}-{full_ver}-installer.jar");
    let installer_path = state.root.join("runtimes").join(format!("{installer_name}-{full_ver}-installer.jar"));
    std::fs::create_dir_all(installer_path.parent().ok_or("安装器路径无效")?).map_err(|e| e.to_string())?;

    if !installer_path.exists() {
        let item = DownloadItem {
            url: installer_url.clone(),
            dest: installer_path.clone(),
            sha1: None,
            sha512: None,
            size: None,
            label: format!("{installer_name} 安装器"),
        };
        emit_progress(
            app,
            task_id,
            "loader",
            &format!("正在下载 {installer_name} {full_ver} 安装器…"),
            0,
            1,
            instance,
            source,
        );
        download_many(app.clone(), state, task_id, "loader", vec![item]).await?;
        emit_progress(
            app,
            task_id,
            "loader",
            &format!("{installer_name} {full_ver} 安装器就绪"),
            1,
            1,
            instance,
            source,
        );
    }

    let profile_bytes = crate::archive::read_zip_entry(&installer_path, "install_profile.json")
        .map_err(|e| format!("读取 install_profile.json 失败: {e}"))?;
    let profile_text = String::from_utf8_lossy(&profile_bytes).to_string();
    // substitute common placeholders
    let replaced = profile_text
        .replace("${version}", &full_ver)
        .replace("${mcVersion}", &instance.mc_version)
        .replace("${forgeVersion}", &version)
        .replace("${neoForgeVersion}", &version);
    let profile: serde_json::Value = serde_json::from_str(&replaced).map_err(|e| e.to_string())?;

    // 两种安装器格式：
    //   旧版（≤1.16）：install_profile.json 顶层有 versionInfo，即版本 json；
    //   新版（≥1.17）：install_profile.json 只有 processors 等安装任务，
    //     版本信息在 zip 内独立的 version.json（libraries 含 forge client/universal，
    //     带各自的 maven url，后续库下载流程会按 url 拉取——同 HMCL 的处理方式）。
    // 老式安装器（spec 0，典型如 1.12.2）：既没有 versionInfo，也没有 processors
    // 任务链——forge 本体与部分依赖直接内嵌在 installer 的 `maven/` 目录里。
    // 把它解压到 libraries 就等价于官方安装器的安装动作。
    let is_legacy_spec0 = profile.get("spec").and_then(|v| v.as_i64()) == Some(0);
    if is_legacy_spec0 {
        let libs_root = crate::paths::libraries_dir(state);
        crate::archive::extract_zip_strip(&installer_path, &libs_root, "maven/", &[])
            .map_err(|e| format!("解压内嵌 maven 依赖失败: {e}"))?;
    }
    let version_info = if let Some(v) = profile.get("versionInfo") {
        v.clone()
    } else {
        // 版本 json 路径由 `json` 字段给出（老式多为 "/version.json"）
        let entry = profile
            .get("json")
            .and_then(|v| v.as_str())
            .unwrap_or("/version.json")
            .trim_start_matches('/');
        let bytes = crate::archive::read_zip_entry(&installer_path, entry)
            .map_err(|e| format!("读取版本 json（{entry}）失败: {e}"))?;
        serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| format!("解析版本 json 失败: {e}"))?
    };
    let loader_version_json: VersionJson = serde_json::from_value(version_info)
        .map_err(|e| format!("解析 Forge 版本信息失败: {e}"))?;

    // 新版安装器（spec 1，Forge ≥1.17 / NeoForge）的 version.json 用 inheritsFrom
    // 继承 vanilla，只覆盖 mainClass/arguments 并追加 libraries。不能直接用
    // loader_version_json 覆盖 vanilla——否则 vanilla 的 arguments.jvm（含
    // -cp ${classpath}）丢失，Java 启动时没有 classpath，报
    // ClassNotFoundException: net.neoforged.fml.startup.Client。
    // 老式安装器（spec 0，≤1.16）的 versionInfo 是自包含的完整版本 json，
    // 不继承 vanilla，直接用。
    let mut patched = if is_legacy_spec0 {
        loader_version_json
    } else {
        let mut base = vanilla.clone();
        base.main_class = loader_version_json.main_class.clone();
        base.inherits_from = loader_version_json.inherits_from.clone();
        // 合并 arguments。正常情况下加载器的 version.json 用 inheritsFrom 继承
        // vanilla，只含追加项（--add-opens / --fml.neoForgeVersion 等），vanilla
        // 的 jvm/game args 在前（含 -cp ${classpath}、--username 等），加载器的
        // 追加在后。
        // 但 NeoForge 26.x 的 version.json 虽然带 inheritsFrom，arguments.game
        // 却包含完整的 vanilla game args——直接 extend 会和 vanilla 的重复，导致
        // "Duplicate entries for username" 错误。检测：如果加载器的 args 含
        // vanilla 标志性参数（--username / -cp），说明是完整列表，直接替换。
        if let Some(loader_args) = &loader_version_json.arguments {
            let args = base.arguments.get_or_insert_with(|| Arguments { game: None, jvm: None });
            if let Some(loader_jvm) = &loader_args.jvm {
                let is_full_jvm = loader_jvm.iter().any(|av| {
                    matches!(av, ArgumentValue::Str(s) if s == "-cp" || s == "${classpath}")
                });
                if is_full_jvm {
                    args.jvm = Some(loader_jvm.clone());
                } else {
                    args.jvm.get_or_insert_with(Vec::new).extend(loader_jvm.iter().cloned());
                }
            }
            if let Some(loader_game) = &loader_args.game {
                let is_full_game = loader_game.iter().any(|av| {
                    matches!(av, ArgumentValue::Str(s) if s == "--username")
                });
                if is_full_game {
                    args.game = Some(loader_game.clone());
                } else {
                    args.game.get_or_insert_with(Vec::new).extend(loader_game.iter().cloned());
                }
            }
        }
        // 追加加载器的 libraries（universal/client 在后续逻辑继续 push）
        for lib in &loader_version_json.libraries {
            base.libraries.push(lib.clone());
        }
        base
    };

    // 新版安装器：forge 本体 jar（universal / client）不在 version.json 的库列表里。
    //   - universal：install_profile.libraries 提供，downloads 元数据齐全；
    //   - client：maven 上有现成的 {path}:client jar，与 universal 同 maven base
    //     （安装器的 processors 链只是"从原版 jar 补丁生成"它的另一条路，
    //     直接用 maven 现成产物，与 HMCL 的处理一致）。
    // 注意：install_profile.libraries 的其余条目（jopt-simple 6.x、lzma-java 等）
    // 是 processors 安装期工具链，不能进运行时 classpath——例如 jopt-simple
    // 6.x 的模块名是 joptsimple，而 modlauncher 要求的模块名是 jopt.simple
    // （5.0.4 的自动推导名），全量合并会直接导致模块解析失败。
    let mut forge_maven_base: Option<String> = None;
    if let Some(installer_libs) = profile.get("libraries").and_then(|v| v.as_array()) {
        for lib in installer_libs {
            let Ok(l) = serde_json::from_value::<Library>(lib.clone()) else { continue };
            if !l.name.ends_with(":universal") {
                continue;
            }
            if let Some(dl) = l.downloads.as_ref().and_then(|d| d.artifact.as_ref()) {
                if let Some(rel) = crate::models::maven_to_path(&l.name) {
                    let rel_s = rel.to_string_lossy().replace('\\', "/");
                    if let Some(idx) = dl.url.find(&rel_s) {
                        forge_maven_base = Some(dl.url[..idx].to_string());
                    }
                }
            }
            patched.libraries.push(l);
        }
    }
    // 老式安装器没有 `:client` 产物（forge 本体内嵌在 installer 里），
    // 按新版那样拼 `:client` 去 maven 取必然 404。
    if !is_legacy_spec0 {
      if let Some(path_str) = profile.get("path").and_then(|v| v.as_str()) {
        let client_name = format!("{path_str}:client");
        if crate::models::maven_to_path(&client_name).is_some() {
            // url 字段必须是 maven base URL（如 https://maven.minecraftforge.net/），
            // 而非完整 jar 路径——下载代码会用 url + maven_to_path(name) 拼出完整 URL。
            let url = forge_maven_base
                .unwrap_or_else(|| "https://maven.minecraftforge.net/".to_string());
            patched.libraries.push(Library {
                name: client_name,
                url: Some(url),
                downloads: None,
                rules: None,
                natives: None,
                extract: None,
            });
        }
      }
      // NeoForge 26.x：install_profile.json 没有 path 字段，patched client jar
      // 由 processors 生成，坐标在 data.PATCHED.client 里（如
      // [net.neoforged:minecraft-client-patched:26.3.0.48-beta]）。必须加到
      // libraries 才能进 classpath，否则启动报 patched Minecraft jar is missing。
      if let Some(patched_coord) = profile
          .get("data")
          .and_then(|d| d.get("PATCHED"))
          .and_then(|p| p.get("client"))
          .and_then(|c| c.as_str())
          .and_then(|s| s.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
      {
          if crate::models::maven_to_path(patched_coord).is_some() {
              patched.libraries.push(Library {
                  name: patched_coord.to_string(),
                  url: None,
                  downloads: None,
                  rules: None,
                  natives: None,
                  extract: None,
              });
          }
      }
    }

    // ensure essential vanilla pieces exist
    if patched.asset_index.is_none() {
        patched.asset_index = vanilla.asset_index.clone();
    }
    if patched.downloads.client.is_none() {
        patched.downloads.client = vanilla.downloads.client.clone();
    }
    if patched.java_version.is_none() {
        patched.java_version = vanilla.java_version.clone();
    }
    if patched.logging.is_none() {
        patched.logging = vanilla.logging.clone();
    }
    // forge 的 version.json 只带它自己的 game args（--launchTarget/--fml.*），
    // vanilla 的用户参数（--username/--version/--accessToken/--gameDir 等）
    // 在 vanilla json 里——不合并的话 MC Main 报
    // Missing required option(s) [accessToken, version]。
    // 合并顺序：vanilla 用户参数在前，forge 追加在后。
    if let Some(vanilla_args) = &vanilla.arguments {
        match &mut patched.arguments {
            Some(pa) => {
                // 新版 NeoForge/Forge 的 version.json 自带完整 vanilla game args，
                // 前面的合并逻辑已经识别并整组替换过；这里再拼一次会让
                // ModLauncher 报 MultipleArgumentsForOptionException（gameDir 重复）。
                let already_full = pa.game.as_ref().map_or(false, |g| {
                    g.iter().any(|av| {
                        matches!(av, ArgumentValue::Str(s) if s == "--username")
                    })
                });
                if !already_full {
                    let mut merged = vanilla_args.game.clone().unwrap_or_default();
                    merged.extend(pa.game.take().unwrap_or_default());
                    pa.game = Some(merged);
                }
            }
            None => patched.arguments = Some(vanilla_args.clone()),
        }
    }
    // 新版 version.json 只含 forge 自身库，不带 vanilla 的 LWJGL natives 库；
    // 不合并的话 install_game 没有任何带 natives 的条目可解压，启动时
    // 报「缺少 natives 目录」。vanilla 库追加在后，重名交给 dedupe 去重。
    patched.libraries.extend(vanilla.libraries.clone());
    dedupe_libraries(&mut patched.libraries);
    Ok(patched)
}

fn meta_library_to_library(ml: &MetaLibrary) -> Library {
    Library {
        name: ml.name.clone(),
        url: ml.url.clone(),
        downloads: None,
        rules: None,
        natives: None,
        extract: None,
    }
}

async fn latest_stable_loader(
    state: &AppState,
    base: &str,
    mc_version: &str,
) -> Result<String, String> {
    let url = format!("{base}/{mc_version}");
    let list: Vec<serde_json::Value> = crate::download::get_json(&state.client, &url).await?;
    for entry in &list {
        let stable = entry
            .get("loader")
            .and_then(|l| l.get("stable"))
            .and_then(|s| s.as_bool())
            .unwrap_or(false);
        if stable {
            if let Some(v) = entry.get("loader").and_then(|l| l.get("version")).and_then(|v| v.as_str()) {
                return Ok(v.to_string());
            }
        }
    }
    if let Some(v) = list
        .first()
        .and_then(|e| e.get("loader"))
        .and_then(|l| l.get("version"))
        .and_then(|v| v.as_str())
    {
        return Ok(v.to_string());
    }
    Err("没有可用的加载器版本".into())
}

/// Fetch available loader versions for a Minecraft version.
pub async fn loader_versions(
    state: &AppState,
    loader: LoaderType,
    mc_version: &str,
) -> Result<Vec<String>, String> {
    match loader {
        LoaderType::Fabric | LoaderType::Quilt => {
            let base = match loader {
                LoaderType::Fabric => "https://meta.fabricmc.net/v2/versions/loader",
                _ => "https://meta.quiltmc.org/v3/versions/loader",
            };
            let url = format!("{}/{mc_version}", crate::mirror::rewrite(state, base));
            let list: Vec<serde_json::Value> = crate::download::get_json(&state.client, &url).await?;
            let versions: Vec<String> = list
                .into_iter()
                .filter_map(|e| e.get("loader")?.get("version")?.as_str().map(|s| s.to_string()))
                .collect();
            Ok(crate::maven::sort_version_desc(versions))
        }
        LoaderType::Forge | LoaderType::NeoForge => {
            let (url, prefix) = match loader {
                LoaderType::Forge => (
                    "https://maven.minecraftforge.net/net/minecraftforge/forge/maven-metadata.xml",
                    format!("{}-", mc_version),
                ),
                _ => (
                    "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml",
                    {
                        let stripped = mc_version.strip_prefix("1.").unwrap_or(mc_version);
                        format!("{stripped}.")
                    },
                ),
            };
            let url = crate::mirror::rewrite(state, url);
            let xml = crate::download::get_text(&state.client, &url).await?;
            let versions = crate::maven::parse_maven_versions(&xml);
            if loader == LoaderType::Forge {
                Ok(sort_mc_versions(versions, &prefix))
            } else {
                // neoforge: 保留完整版本号（如 "21.1.65"），newest first
                let kept: Vec<String> = versions
                    .into_iter()
                    .filter(|v| v.starts_with(&prefix))
                    .collect();
                Ok(crate::maven::sort_version_desc(kept))
            }
        }
        LoaderType::Vanilla => Ok(vec![]),
    }
}

/// Emit an install task progress event carrying instance + source context.
pub fn emit_progress<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    task_id: u64,
    stage: &str,
    message: &str,
    done: usize,
    total: usize,
    instance: &Instance,
    source: &str,
) {
    let _ = app.emit(
        "install://progress",
        InstallProgress {
            task_id,
            stage,
            message,
            done,
            total,
            instance_id: &instance.id,
            instance_name: &instance.name,
            source,
            cancellable: (stage != "done"
                && app.try_state::<AppState>().is_some_and(|state| state.jobs.has_install(task_id)))
                .then_some(true),
            ok: None,
        },
    );
}

#[cfg(test)]
mod done_payload_tests {
    use super::*;
    use crate::models::LoaderType;

    fn inst() -> Instance {
        Instance {
            id: "abc123".into(),
            name: "测试实例".into(),
            mc_version: "1.20.1".into(),
            loader: LoaderType::Fabric,
            ..Default::default()
        }
    }

    #[test]
    fn processor_output_must_be_a_readable_jar_before_install_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let version: VersionJson = serde_json::from_value(serde_json::json!({
            "id": "forge",
            "libraries": [
                {"name": "example:remote:1", "url": "https://example.invalid/"},
                {"name": "example:patched:1", "downloads": {
                    "artifact": {"url": "", "sha1": "", "size": 0}
                }}
            ]
        })).unwrap();
        let missing = || version_json_missing_local_lib(&version, temp.path());
        assert_eq!(missing().as_deref(), Some("example:patched:1"));
        let jar = temp.path().join("example/patched/1/patched-1.jar");
        std::fs::create_dir_all(jar.parent().unwrap()).unwrap();
        std::fs::write(&jar, b"incomplete").unwrap();
        assert_eq!(missing().as_deref(), Some("example:patched:1"));
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&jar).unwrap());
        writer.start_file("example.class", zip::write::SimpleFileOptions::default()).unwrap();
        writer.finish().unwrap();
        assert_eq!(missing(), None);
    }

    /// 失败收尾必须带 ok=false（前端据此把卡片标为失败并停止转圈）
    #[test]
    fn failure_payload_marks_ok_false() {
        let p = serde_json::to_value(done_event_payload(7, &inst(), "整合包：测试", false, "游戏安装失败：磁盘已满")).unwrap();
        assert_eq!(p["stage"], "done");
        assert_eq!(p["taskId"], 7);
        assert_eq!(p["ok"], false);
        assert_eq!(p["done"], 0);
        assert_eq!(p["total"], 0);
        assert_eq!(p["message"], "游戏安装失败：磁盘已满");
    }

    /// 成功收尾：进度打满且不写 ok=false（前端按缺失即成功处理）
    #[test]
    fn success_payload_has_full_progress_without_fail_flag() {
        let p = serde_json::to_value(done_event_payload(9, &inst(), "游戏安装 1.20.1 fabric", true, "游戏文件就绪")).unwrap();
        assert_eq!(p["stage"], "done");
        assert_eq!(p["done"], 1);
        assert_eq!(p["total"], 1);
        assert!(
            p.get("ok").is_none(),
            "成功事件不应带 ok 字段（前端以 ok !== false 判定成功）"
        );
    }

    /// 载荷必须带上任务与实例标识，否则下载中心无法把事件归到正确的卡片
    #[test]
    fn payload_carries_identity_fields() {
        let p = serde_json::to_value(done_event_payload(42, &inst(), "加载器：forge 1.12.2", false, "任务未正常结束")).unwrap();
        assert_eq!(p["taskId"], 42);
        assert_eq!(p["instanceId"], "abc123");
        assert_eq!(p["instanceName"], "测试实例");
        assert_eq!(p["source"], "加载器：forge 1.12.2");
    }
}

