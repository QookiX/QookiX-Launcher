use crate::models::*;
use crate::state::AppState;
use crate::util::rules_allow;
use crate::runtime_jobs::ProcessLease;
use crate::task_events::{LaunchProgress, LaunchState, LaunchStateEvent};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tauri::{Emitter, Manager};

#[derive(Clone)]
pub struct ResolvedAccount {
    pub username: String,
    pub uuid: String,
    pub access_token: String,
    pub user_type: String,
    /// JSON string passed to the game via `${user_properties}`.
    /// For Microsoft accounts this is filled with the `textures` property so
    /// legacy versions (e.g. 1.12.2) render the online skin without relying on
    /// a runtime sessionserver fetch. Defaults to `"{}"` for offline accounts.
    pub user_properties: String,
    /// Yggdrasil（authlib-injector 皮肤站）账号的 API root；其它账号为 None。
    /// 启动时会据此准备 authlib-injector 并注入 javaagent。
    pub yggdrasil_server: Option<String>,
}

#[derive(Clone)]
struct LaunchContext {
    instance: Instance,
    settings: Settings,
    #[allow(dead_code)]
    java: JavaInfo,
    version_json: VersionJson,
    classpath: String,
    natives_dir: PathBuf,
    instance_dir: PathBuf,
    assets_dir: PathBuf,
    libraries_dir: PathBuf,
    version_dir: PathBuf,
    account: ResolvedAccount,
    resolution: Option<(u32, u32)>,
    world: Option<String>,
    server: Option<String>,
    /// 皮肤站账号：(authlib-injector.jar 路径, Yggdrasil API root)。
    authlib_injector: Option<(PathBuf, String)>,
}

/// Launch a game instance. Emits `launch://log`, `launch://state` events.
/// `world` (optional) directly joins a singleplayer world via quick play.
/// `server` (optional) directly joins a multiplayer server.
pub async fn launch_game(
    app: tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    account: ResolvedAccount,
    world: Option<String>,
    server: Option<String>,
    lease: ProcessLease,
) -> Result<LaunchResult, String> {
    let task_id = lease.task_id;
    let mut settings = state.settings().clone();
    // Resolve effective Microsoft Client ID (built-in or user-configured)
    if let Ok(id) = crate::accounts::effective_ms_client_id(state) {
        settings.ms_client_id = id;
    }
    let version_path = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.json", instance.id));
    if !version_path.exists() {
        return Err("游戏尚未安装，请先点击「安装游戏」".into());
    }
    let text = std::fs::read_to_string(&version_path).map_err(|e| e.to_string())?;
    let mut version_json: VersionJson =
        serde_json::from_str(&text).map_err(|e| format!("版本元数据损坏: {e}"))?;
    // ensure natives-related JVM args point at the natives dir itself
    // (idempotent; also covers instances patched before this fix)
    crate::install::normalize_natives_args(&mut version_json);

    // 旧版 forge_patch 不合并 vanilla 的 arguments.jvm，导致 NeoForge/Forge
    // 版本 json 丢失 -cp ${classpath}，Java 启动报 ClassNotFoundException。
    // 检测到这种情况自动重新安装修复，无需用户手动操作。
    if !crate::install::version_json_has_classpath(&version_json) {
        let _ = app.emit("launch://log", serde_json::json!({
            "instanceId": &instance.id, "stream": "out",
            "line": "[修复] 版本元数据缺少 classpath 参数，正在重新安装游戏文件…"
        }));
        crate::install::install_game(app.clone(), state, instance, Some(&lease.cancel)).await?;
        let text = std::fs::read_to_string(&version_path).map_err(|e| e.to_string())?;
        version_json = serde_json::from_str(&text).map_err(|e| format!("版本元数据损坏: {e}"))?;
        crate::install::normalize_natives_args(&mut version_json);
    }

    // NeoForge 26.x 的 patched client jar（minecraft-client-patched）由 installer
    // 的 processors 链生成。如果 processors 未执行（如旧版 full_ver 不匹配导致
    // installer 路径错误而被跳过），patched jar 缺失，启动报
    // "The patched Minecraft jar is missing"。检测并自动修复。
    let libs_dir = crate::paths::libraries_dir(state);
    if let Some(missing) = crate::install::version_json_missing_local_lib(&version_json, &libs_dir) {
        let _ = app.emit("launch://log", serde_json::json!({
            "instanceId": &instance.id, "stream": "out",
            "line": format!("[修复] 本地库 {missing} 缺失，正在重新执行安装任务…")
        }));
        crate::install::install_game(app.clone(), state, instance, Some(&lease.cancel)).await?;
        let text = std::fs::read_to_string(&version_path).map_err(|e| e.to_string())?;
        version_json = serde_json::from_str(&text).map_err(|e| format!("版本元数据损坏: {e}"))?;
        crate::install::normalize_natives_args(&mut version_json);
    }

    emit_progress(&app, &instance.id, task_id, "正在检查 Java 运行时…", 40);
    let java = ensure_java(&app, state, instance, &version_json).await?;

    let instance_dir = state.instances_dir().join(&instance.id);
    let natives_dir = instance_dir.join("natives");
    if !natives_dir.exists() {
        return Err("缺少 natives 目录，请重新安装游戏".into());
    }
    let resolution = instance.resolution;

    // Ensure the game launches in Chinese
    set_chinese_lang(&instance_dir, &instance.mc_version);

    let account = account;

    // Offline skin: build a resource pack and enable it in options.txt.
    // (Previously we injected the PNG directly into client.jar, but that
    // triggered antivirus heuristics — binary patching + META-INF signature
    // removal.  The resource-pack approach mirrors PCL2 and is AV-safe.)
    if account.user_type == "legacy" {
        let skin_file = state.root.join("skins").join("offline").join(format!("{}.png", account.uuid));
        if skin_file.exists() {
            if let Some(skin_bytes) = std::fs::read(&skin_file).ok() {
                let current_hash = crate::util::file_sha1(&skin_file).unwrap_or_default();
                let marker = instance_dir.join(".qookix-skin-pack");
                let already_built = std::fs::read_to_string(&marker)
                    .map(|h| h.trim() == current_hash)
                    .unwrap_or(false);
                if !already_built {
                    let _ = app.emit("launch://log", serde_json::json!({
                        "instanceId": instance.id,
                        "stream": "out",
                        "line": "正在应用离线皮肤…",
                    }));
                    build_skin_resourcepack(&instance_dir, &skin_bytes)?;
                    crate::fsutil::fs_best_effort("write", &marker, std::fs::write(&marker, current_hash));
                }
            }
        }
    } else {
        // Non-offline account: remove any leftover skin pack so it doesn't
        // override the server-provided skin.
        let skin_pack = instance_dir.join("resourcepacks").join("QookiX_Skin.zip");
        if skin_pack.exists() {
            crate::fsutil::fs_best_effort("remove_file", &skin_pack, std::fs::remove_file(&skin_pack));
            disable_resource_pack(&instance_dir, "QookiX_Skin.zip");
        }
    }

    emit_progress(&app, &instance.id, task_id, "正在准备启动参数…", 60);

    // ---- classpath ----
    let features = features_map(resolution.is_some());
    let mut lib_entries = resolve_classpath_entries(state, &version_json, &features);

    // Forge/NeoForge 的 `:client` 和 `:universal` 两个产物都不该进 classpath：
    // FML 会用 `--fml.neoForgeVersion` + `-DlibraryDirectory` 自己从 libraries
    // 定位它们，并组装成模块层。手动塞进去会出两种致命错误（都是实测踩到的）：
    //
    // 1) `:client` 里是重映射过的完整 MC 类，与 FML 提供的 minecraft 模块形成
    //    split package：
    //      ResolutionException: Module minecraft contains package net.minecraft...
    //      module neoforge exports package net.minecraft... to minecraft
    // 2) `:universal` 只是被当成普通 classpath jar，FML 不会把它注册成 neoforge
    //    mod，于是所有模组都报
    //      Mod ID: 'neoforge' ... Actual version: '[MISSING]'
    //    看起来像"几十个模组全缺前置"，实际是加载器本体没注册。
    //
    // 这两个错误叠在一起时，游戏甚至走不到模组构造阶段。
    if matches!(
        instance.loader,
        crate::models::LoaderType::Forge | crate::models::LoaderType::NeoForge
    ) {
        lib_entries.retain(|e| {
            let n = e.name.as_str();
            let loader_self =
                n.starts_with("net.neoforged:neoforge:") || n.starts_with("net.minecraftforge:forge:");
            !(loader_self && (n.ends_with(":client") || n.ends_with(":universal") || n.contains(":client:")))
        });
    }

    // 启动前依赖完整性检查：classpath 里指向不存在/损坏的 jar 时，Java 只会抛
    // ClassNotFoundException（典型如 org/lwjgl/Version），而 Fabric 会把它包装成
    // 「A mod crashed on startup!」指向最后一个被加载的模组——用户拿着这行根本
    // 无从下手。这里提前拦下，直接告诉用户是依赖坏了、该怎么修。
    let mut broken_base: Vec<String> = Vec::new();
    let mut broken_other = 0usize;
    for e in &lib_entries {
        if let Err(why) = entry_state(e) {
            if is_base_library(&e.name) {
                broken_base.push(format!("{}（{why}）", e.name));
            } else {
                broken_other += 1;
            }
        }
    }
    if !broken_base.is_empty() {
        let sample = broken_base.iter().take(3).cloned().collect::<Vec<_>>().join("、");
        return Err(format!(
            "游戏依赖不完整：{} 个基础库文件缺失或损坏（{}{}）。这不是模组的问题——请回到实例页点击「重新安装游戏」修复依赖后再启动。",
            broken_base.len(),
            sample,
            if broken_base.len() > 3 { " 等" } else { "" }
        ));
    }
    if broken_other > 0 {
        let _ = app.emit("launch://log", serde_json::json!({
            "instanceId": instance.id, "stream": "out",
            "line": format!("[警告] libraries 里有 {broken_other} 个依赖文件缺失或损坏；若启动失败，请在实例页重新安装游戏补齐。"),
        }));
    }

    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut classpath: Vec<String> = lib_entries
        .iter()
        .map(|e| e.path.to_string_lossy().to_string())
        .collect();
    let client_jar = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.jar", instance.id));
    if client_jar.exists() {
        classpath.push(client_jar.to_string_lossy().to_string());
    }
    let classpath_str = classpath.join(sep);

    // 皮肤站账号：准备 authlib-injector（javaagent），游戏内才能呈现皮肤/披风
    let authlib_injector = match &account.yggdrasil_server {
        Some(root) => {
            let _ = app.emit(
                "launch://log",
                serde_json::json!({
                    "instanceId": &instance.id, "stream": "out",
                    "line": format!("[皮肤站] 正在准备 authlib-injector（{}）…", root)
                }),
            );
            match crate::yggdrasil::ensure_authlib_injector(state, root).await {
                Ok(jar) => Some((jar, root.clone())),
                Err(e) => return Err(format!("皮肤站组件准备失败: {e}")),
            }
        }
        None => None,
    };

    let ctx = LaunchContext {
        instance: instance.clone(),
        settings: settings.clone(),
        java: java.clone(),
        version_json: version_json.clone(),
        classpath: classpath_str,
        natives_dir,
        instance_dir,
        assets_dir: crate::paths::assets_dir(state),
        libraries_dir: crate::paths::libraries_dir(state),
        version_dir: crate::paths::resolve_version_dir(state, &instance.id),
        account,
        resolution,
        world,
        server,
        authlib_injector,
    };

    let args = build_args(&ctx);

    // Diagnostic: Java path + authlib version, to compare with PCL.
    let authlib = ctx
        .classpath
        .split(if cfg!(windows) { ';' } else { ':' })
        .find(|p| p.contains("authlib"))
        .unwrap_or("<no authlib>");
    let _ = app.emit("launch://log", serde_json::json!({
        "instanceId": &instance.id, "stream": "out",
        "line": format!("[环境诊断] Java={} (major={}), authlib={}", java.path, java.major, authlib)
    }));

    let mut cmd = Command::new(&java.path);
    cmd.args(&args)
        .current_dir(&ctx.instance_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // write launch log file
    let log_path = state.logs_dir().join(format!(
        "{}-{}.log",
        instance.id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(state.logs_dir()).map_err(|e| e.to_string())?;
    // Never write the raw access token into the launch log.
    let logged = mask_secret_args(&args);
    crate::fsutil::fs_best_effort("write", &log_path, std::fs::write(&log_path, format!("$ java {}\n", logged.join(" "))));

    emit_progress(&app, &instance.id, task_id, "正在启动游戏进程…", 80);

    if lease.cancel.is_cancelled() {
        return Err("启动已取消".into());
    }
    let child = tokio::process::Command::from(cmd)
        .spawn()
        .map_err(|e| format!("启动 Java 失败: {e}"))?;
    let pid = child.id().unwrap_or(0);
    // 游玩计时起点：进程成功 spawn 的时刻
    let started = std::time::Instant::now();
    // 冒险日志：记下这次游玩的开始（退出时补结束时间；强杀也能补上）
    let session_id = crate::instances::start_play_session(state, &instance.id);
    emit_progress(&app, &instance.id, task_id, "启动成功，正在等待游戏窗口…", 100);
    lease.set_pid(pid);
    emit_state(&app, &instance.id, task_id, LaunchState::Running, pid, None);
    let _ = app.emit(
        "launch://pid",
        serde_json::json!({ "instanceId": instance.id, "taskId": task_id, "pid": pid, "logPath": log_path.to_string_lossy() }),
    );
    // 时光机：开启后随游戏启动跑截图引擎（游戏退出自动停）
    crate::timemachine::start_engine(app.clone(), instance.id.clone(), pid);

    // stream stdout/stderr in the background
    let app2 = app.clone();
    let inst_id = instance.id.clone();
    let logs_dir = state.logs_dir();
    let inst_dir = ctx.instance_dir.clone();
    let auto_world = ctx.world.clone();
    let auto_game_version = Some(instance.mc_version.clone());
    let auto_backup_on_exit = instance.auto_backup_on_exit;
    let launch_started_at = crate::util::now_secs();
    tauri::async_runtime::spawn(async move {
        let outcome = stream_output(&app2, child, logs_dir.clone(), inst_id.clone(), &lease.cancel).await;
        // 累计游玩时长：进程退出（含强杀）都会走到这里；写入完成后再发 exited
        // 状态事件，保证前端刷新时已能读到最新时长。
        let played_secs = started.elapsed().as_secs();
        if played_secs > 0 {
            let st = app2.state::<AppState>();
            crate::instances::add_play_time(st.inner(), &inst_id, played_secs);
        }
        // 冒险日志：给这次游玩补上结束时间（进程被系统直接杀掉时才留空）
        if let Some(sid) = session_id {
            let st = app2.state::<AppState>();
            crate::instances::end_play_session(st.inner(), sid);
        }
        emit_state(&app2, &inst_id, task_id, LaunchState::Exited, pid, outcome);
        let _ = app2.emit(
            "launch://exit",
            serde_json::json!({ "instanceId": inst_id, "taskId": task_id, "code": outcome }),
        );
        let stopped = lease.cancel.is_cancelled();
        drop(lease);
        // 崩溃检查：进程异常退出时分析日志与崩溃文件并弹窗提示
        if !stopped && outcome != Some(0) {
            if let Some(diag) = diagnose_crash(&inst_dir, &logs_dir, &inst_id, outcome) {
                let mut v = serde_json::to_value(&diag).unwrap_or_default();
                v["instanceId"] = serde_json::json!(inst_id);
                let _ = app2.emit("launch://crash", v);
            }
        }
        // 云存档自动同步：从某个世界启动且该世界开启了自动同步时，退出后上传
        if let Some(world) = auto_world.clone() {
            let st = app2.state::<AppState>();
            let gv = auto_game_version.clone().unwrap_or_default();
            if let Err(e) =
                crate::cloud_sync::auto_upload_after_exit(st.inner(), &inst_id, &world, &gv).await
            {
                let _ = app2.emit(
                    "launch://log",
                    serde_json::json!({
                        "instanceId": inst_id,
                        "stream": "err",
                        "line": format!("[云同步] 自动上传失败: {e}"),
                    }),
                );
            }
        }
        // 本地存档自动备份：实例开启了「退出后自动备份」且游戏正常退出时，为本次游玩过的世界创建快照
        if auto_backup_on_exit && !stopped && outcome == Some(0) {
            let app_bk = app2.clone();
            let iid_bk = inst_id.clone();
            let aw_bk = auto_world.clone();
            let res = tokio::task::spawn_blocking(move || {
                let st = app_bk.state::<AppState>();
                crate::world_backup::auto_backup_after_exit(
                    st.inner(),
                    &iid_bk,
                    aw_bk.as_deref(),
                    launch_started_at,
                )
            })
            .await;
            match res {
                Ok(Ok(worlds)) if !worlds.is_empty() => {
                    let _ = app2.emit(
                        "world-backup://auto-done",
                        serde_json::json!({ "instanceId": inst_id, "worlds": worlds }),
                    );
                }
                Ok(Err(e)) => {
                    let _ = app2.emit(
                        "launch://log",
                        serde_json::json!({
                            "instanceId": inst_id,
                            "stream": "err",
                            "line": format!("[自动备份] 本地存档备份失败: {e}"),
                        }),
                    );
                }
                Err(e) => {
                    let _ = app2.emit(
                        "launch://log",
                        serde_json::json!({
                            "instanceId": inst_id,
                            "stream": "err",
                            "line": format!("[自动备份] 任务异常: {e}"),
                        }),
                    );
                }
                _ => {}
            }
        }
    });

    Ok(LaunchResult { pid, task_id })
}

async fn stream_output(
    app: &tauri::AppHandle,
    mut child: tokio::process::Child,
    logs_dir: PathBuf,
    instance_id: String,
    cancel: &tokio_util::sync::CancellationToken,
) -> Option<i32> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let write_log = std::fs::File::create(logs_dir.join(format!("{instance_id}-live.log")))
        .ok()
        .map(|file| std::sync::Arc::new(std::sync::Mutex::new(file)));

    /// 按行转发子进程输出。
    ///
    /// **不能用 `lines()`**：它要求每行都是合法 UTF-8，老版本游戏（1.8.x）按系统
    /// ANSI 代码页（GBK）输出中文时，第一行非法字节就会让 `next_line()` 返回 Err、
    /// 循环直接结束——表现为"实时日志看着看着就不动了"，而且 live.log 也被截断。
    /// 所以按字节读行、再用 util::decode_text 解码。
    async fn pump<R>(
        reader: R,
        app: tauri::AppHandle,
        id: String,
        stream: &'static str,
        log: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>,
    ) where
        R: tokio::io::AsyncRead + Unpin,
    {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(reader);
        let mut buf: Vec<u8> = Vec::new();
        // 单行上限 1 MiB：-mod 或异常进程可能吐出无换行巨行，别让它无限占内存/撑爆事件
        const MAX_LINE: u64 = 1024 * 1024;
        loop {
            buf.clear();
            match tokio::io::AsyncReadExt::take(&mut reader, MAX_LINE)
                .read_until(b'\n', &mut buf)
                .await
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(buf.last(), Some(b'\n') | Some(b'\r')) {
                buf.pop();
            }
            let line = crate::util::decode_text(&buf);
            let _ = app.emit(
                "launch://log",
                serde_json::json!({ "instanceId": id, "stream": stream, "line": line }),
            );
            if let Some(mut f) = log.as_ref().and_then(|log| log.lock().ok()) {
                use std::io::Write;
                let _ = writeln!(f, "{line}");
            }
        }
    }

    let mut tasks = Vec::new();
    if let Some(out) = stdout {
        let (app2, id2, log2) = (app.clone(), instance_id.clone(), write_log.clone());
        tasks.push(tauri::async_runtime::spawn(async move {
            pump(out, app2, id2, "out", log2).await;
        }));
    }
    if let Some(err) = stderr {
        let (app2, id2, log2) = (app.clone(), instance_id.clone(), write_log.clone());
        tasks.push(tauri::async_runtime::spawn(async move {
            pump(err, app2, id2, "err", log2).await;
        }));
    }

    let status = tokio::select! {
        status = child.wait() => status,
        _ = cancel.cancelled() => stop_child(&mut child).await,
    }.ok();
    for mut task in tasks {
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await.is_err() {
            task.abort();
        }
    }
    status.map(|s| s.code().unwrap_or(-1))
}

async fn stop_child(child: &mut tokio::process::Child) -> std::io::Result<std::process::ExitStatus> {
    use std::time::Duration;
    if let Some(pid) = child.id() {
        #[cfg(windows)]
        let mut request = {
            let mut command = tokio::process::Command::new("taskkill");
            command.args(["/PID", &pid.to_string()]).creation_flags(0x0800_0000);
            command
        };
        #[cfg(not(windows))]
        let mut request = {
            let mut command = tokio::process::Command::new("kill");
            command.args(["-15", &pid.to_string()]);
            command
        };
        request.kill_on_drop(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), request.output()).await;
        if let Ok(status) = tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
            return status;
        }
        #[cfg(windows)]
        {
            let mut force = tokio::process::Command::new("taskkill");
            force
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .creation_flags(0x0800_0000)
                .kill_on_drop(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), force.output()).await;
        }
        let _ = child.start_kill();
    }
    child.wait().await
}

pub async fn kill_game(state: &AppState) -> Result<(), String> {
    let pending = state.jobs.request_game_shutdowns();
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        for finished in pending {
            finished.cancelled().await;
        }
    }).await.map_err(|_| "游戏仍在退出或清理启动任务，请稍候".into())
}

pub fn is_running(state: &AppState) -> bool {
    !state.jobs.game_pids().is_empty()
}

// ---------------------------------------------------------------------------
// Java selection
// ---------------------------------------------------------------------------

/// Required Java major version for an instance: from the version JSON, with the
/// client jar's class-file version as an authoritative fallback.
pub fn required_java_for(state: &AppState, instance: &Instance) -> u32 {
    let mut required = 8u32;
    let version_path = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.json", instance.id));
    if let Ok(text) = std::fs::read_to_string(&version_path) {
        if let Ok(vj) = serde_json::from_str::<VersionJson>(&text) {
            if let Some(j) = vj.java_version {
                required = j.major_version;
            }
        }
    }
    let jar = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.jar", instance.id));
    if let Some(class_major) = crate::archive::jar_class_version(&jar) {
        let from_jar = class_major.saturating_sub(44);
        if from_jar > required {
            required = from_jar;
        }
    }
    required
}

/// Get detected Java list from cache. Re-scans if cache is older than 5 minutes.
async fn get_detected_java(state: &AppState) -> Vec<JavaInfo> {
    // Prefer in-memory results (loaded from the persisted cache at startup;
    // refreshed on demand or after a runtime download invalidates it).
    if let Some((_, list)) = state.java_cache.lock().unwrap().as_ref() {
        return list.clone();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let root = state.root.clone();
    let runtimes = root.join("runtimes");
    let (ts, detected) = tokio::task::spawn_blocking(move || {
        crate::java::cached_detect(&root, &runtimes, now, false)
    })
    .await
    .unwrap_or_else(|_| (now, Vec::new()));
    *state.java_cache.lock().unwrap() = Some((ts, detected.clone()));
    detected
}

/// Parse the update number from a Java version string for ranking.
/// `1.8.0_51` -> 51, `1.8.0_302` -> 302, `17.0.2` -> 2, `21.0.2` -> 2.
/// Used to prefer newer patch releases within the same major version — this
/// avoids picking the ancient Mojang `jre-legacy` (8u51) whose cacerts are too
/// old to validate Mojang's current TLS certificates, causing skin loading to
/// fail with `PKIX path building failed`.
fn java_update_number(version: &str) -> u32 {
    if let Some(idx) = version.find('_') {
        version[idx + 1..]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    } else {
        version
            .split('.')
            .filter_map(|p| p.parse().ok())
            .last()
            .unwrap_or(0)
    }
}

/// Best available Java for the required major: exact match preferred (newest
/// patch release), else highest major.
pub async fn find_best_java(state: &AppState, required: u32) -> Option<JavaInfo> {
    let detected = get_detected_java(state).await;
    detected
        .iter()
        .filter(|j| j.major == required)
        .max_by_key(|j| java_update_number(&j.version))
        .or_else(|| detected.iter().max_by_key(|j| j.major))
        .cloned()
}

pub(crate) async fn ensure_java(
    app: &tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    version_json: &VersionJson,
) -> Result<JavaInfo, String> {
    match pick_java(app, state, instance, version_json).await {
        Ok(j) => Ok(j),
        Err(e) if e.starts_with("NEED_DOWNLOAD:") => {
            let major = e
                .trim_start_matches("NEED_DOWNLOAD:")
                .parse::<u32>()
                .unwrap_or(17);
            let _ = app.emit(
                "launch://log",
                serde_json::json!({
                    "instanceId": instance.id,
                    "stream": "out",
                    "line": format!("未找到合适的 Java，正在自动下载 Java {major} JRE…"),
                }),
            );
            crate::java::download_java_runtime(app.clone(), state, major).await?;
            // 下载后清除检测缓存，确保下一次 pick_java 能发现新装的 Java
            *state.java_cache.lock().unwrap() = None;
            pick_java(app, state, instance, version_json)
                .await
                .map_err(|e2| format!("Java 下载完成但仍无法选择: {e2}"))
        }
        Err(e) => Err(e),
    }
}

async fn pick_java(
    app: &tauri::AppHandle,
    state: &AppState,
    instance: &Instance,
    version_json: &VersionJson,
) -> Result<JavaInfo, String> {
    let mut required = version_json
        .java_version
        .as_ref()
        .map(|j| j.major_version)
        .unwrap_or(8);
    // authoritative fallback: derive the requirement from the client jar itself
    let jar = crate::paths::resolve_version_dir(state, &instance.id).join(format!("{}.jar", instance.id));
    if let Some(class_major) = crate::archive::jar_class_version(&jar) {
        let from_jar = class_major.saturating_sub(44);
        if from_jar > required {
            required = from_jar;
        }
    }

    // Java selection is per-instance only
    if let Some(path) = &instance.java_path {
        let cand = crate::java::probe_java(std::path::Path::new(path))
            .ok_or_else(|| format!("指定的 Java 不可用: {path}"))?;
        if cand.major < required {
            return Err(format!(
                "所选 Java {} 版本过低，该游戏需要 Java {required}+（class 版本要求）\n请安装 JDK {required}（推荐 Adoptium Temurin），或在实例设置中更换 Java",
                cand.version
            ));
        }
        if cand.major > required {
            // 手动指定的高版本不阻断（用户有权覆盖），但必须说清楚风险：
            // 模组可以用 feature bound 限定 javaVersion，高版本会让 FML 把
            // mod 状态判成 broken，而表层报错往往指向毫不相关的模组。
            let _ = app.emit("launch://log", serde_json::json!({
                "instanceId": instance.id,
                "stream": "err",
                "line": format!(
                    "[警告] 所选 Java {} 主版本高于该游戏所需的 Java {}。部分模组会用 feature bound 限定 Java 版本，\
                     高版本可能导致启动失败（且报错常常指向无关的模组），建议改用 Java {}。",
                    cand.version, required, required
                ),
            }));
        }
        return Ok(cand);
    }

    let detected = get_detected_java(state).await;
    let _ = app.emit("launch://log", serde_json::json!({
        "instanceId": instance.id,
        "stream": "out",
        "line": format!("[诊断] 检测到 {} 个 Java: {:?}", detected.len(),
            detected.iter().map(|j| format!("{}(major={},update={})", j.version, j.major, java_update_number(&j.version))).collect::<Vec<_>>()),
    }));
    if detected.is_empty() {
        return Err(format!("NEED_DOWNLOAD:{required}"));
    }
    // Prefer the newest patch release of the required major (e.g. 8u422 over
    // 8u51) — older JREs like Mojang's jre-legacy (8u51) have an outdated
    // cacerts trust store that breaks Mojang TLS (skin/cape lookups).
    let exact = detected
        .iter()
        .filter(|j| j.major == required)
        .max_by_key(|j| java_update_number(&j.version));
    if let Some(j) = exact {
        // Mojang's ancient `jre-legacy` (8u51) has an outdated cacerts trust
        // store that breaks Mojang TLS — skin/cape lookups fail with
        // `PKIX path building failed`. Force a download of a modern Java 8
        // (Adoptium Temurin, current update) instead of using a JRE older
        // than 8u200.
        if j.major == 8 && java_update_number(&j.version) < 200 {
            return Err(format!("NEED_DOWNLOAD:{required}"));
        }
        return Ok(j.clone());
    }
    // 没有精确匹配时，不要拿更高的大版本凑合。
    //
    // Java 大版本之间不保证兼容，模组可以在 mods.toml 里用 feature bound 写死
    // javaVersion 范围。实测 Cobblemon 写的是 `[21,21.999999)`，机器上只有
    // Java 22 时：
    //   Failed to validate feature bounds for mods: [Bound[featureName=javaVersion,
    //     featureBound=[21,21.999999), modInfo=cobblemon ...]]
    // FML 会把这个模组判成越界、整个 mod 状态标记 broken，之后所有的注册事件都
    // 被 "Cowardly refusing to send event ... to a broken mod state" 拒绝，
    // 最后表层的报错却是 "Sodium's config could not be found" —— 完全误导。
    //
    // 所以这里只接受精确的主版本；没有就让调用方去下载（NEED_DOWNLOAD），
    // 而不是将就用一个更高的版本把用户送进一个查不出原因的崩溃。
    Err(format!("NEED_DOWNLOAD:{required}"))
}

/// Redact sensitive arguments (the Minecraft access token) before logging the
/// launch command line to `logs/<instance>-<ts>.log`.
fn mask_secret_args(args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--accessToken" {
            out.push(a.clone());
            if i + 1 < args.len() {
                out.push("***".into());
                i += 2;
                continue;
            }
        } else if a.starts_with("--accessToken=") {
            out.push("--accessToken=***".into());
            i += 1;
            continue;
        }
        out.push(a.clone());
        i += 1;
    }
    out
}

/// Set `lang:zh_CN` (or `zh_cn` for 1.13+) in the instance's `options.txt` so
/// the game launches in Chinese. Only writes the default when the user has not
/// already chosen a language, so their in-game language preference is respected.
fn set_chinese_lang(instance_dir: &std::path::Path, mc_version: &str) {
    let options_path = instance_dir.join("options.txt");
    // Minecraft 1.13+ uses lowercase language codes (zh_cn), older versions use zh_CN
    let parts: Vec<&str> = mc_version.split('.').collect();
    let major: u32 = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let target_line = if major == 1 && minor < 13 { "lang:zh_CN" } else { "lang:zh_cn" };
    if let Ok(text) = std::fs::read_to_string(&options_path) {
        // Respect an existing language choice instead of forcing zh.
        if text.lines().any(|l| l.starts_with("lang:")) {
            return;
        }
        let result = format!("{text}\n{target_line}");
        crate::fsutil::fs_best_effort("write", &options_path, std::fs::write(&options_path, result));
    } else {
        crate::fsutil::fs_best_effort("write", &options_path, std::fs::write(&options_path, target_line));
    }
}

/// Build a resource pack zip (`QookiX_Skin.zip`) containing the offline skin
/// PNG and enable it in the instance's `options.txt`.
///
/// This replaces the old jar-injection approach (`inject_skin_into_jar`) which
/// read `client.jar`, stripped its `META-INF` signatures, rewrote it with
/// `ZipWriter` and overwrote the original.  That sequence — binary patching +
/// signature removal + overwrite — matched the heuristic signature of
/// `Trojan/CoinMiner` jar-backdoor injectors and caused persistent antivirus
/// false-positives on the packaged `setup.exe`.
///
/// The resource-pack strategy mirrors PCL2 (`PCL2 Skin.zip`) and is AV-safe:
/// we only *create* a new zip in `resourcepacks/` and toggle one line in
/// `options.txt`; `client.jar` is never touched.
fn build_skin_resourcepack(instance_dir: &std::path::Path, skin: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let rp_dir = instance_dir.join("resourcepacks");
    std::fs::create_dir_all(&rp_dir).map_err(|e| format!("create resourcepacks: {e}"))?;
    let zip_path = rp_dir.join("QookiX_Skin.zip");

    let buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::write::ZipWriter::new(buf);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    let mcmeta = r#"{"pack":{"pack_format":1,"description":"QookiX Offline Skin"}}"#;
    zip.start_file("pack.mcmeta", opts)
        .map_err(|e| format!("write mcmeta: {e}"))?;
    zip.write_all(mcmeta.as_bytes())
        .map_err(|e| format!("write mcmeta: {e}"))?;

    let skin_paths: &[&str] = &[
        "assets/minecraft/textures/entity/steve.png",
        "assets/minecraft/textures/entity/alex.png",
        "assets/minecraft/textures/entity/player/wide/steve.png",
        "assets/minecraft/textures/entity/player/wide/alex.png",
        "assets/minecraft/textures/entity/player/slim/steve.png",
        "assets/minecraft/textures/entity/player/slim/alex.png",
    ];
    for &p in skin_paths {
        zip.start_file(p, opts).map_err(|e| format!("write entry: {e}"))?;
        zip.write_all(skin).map_err(|e| format!("write skin: {e}"))?;
    }

    let buf = zip.finish().map_err(|e| format!("finish zip: {e}"))?;
    std::fs::write(&zip_path, buf.into_inner()).map_err(|e| format!("save zip: {e}"))?;

    enable_resource_pack(instance_dir, "QookiX_Skin.zip");
    Ok(())
}

/// Add `"file/<pack>"` to the `resourcePacks` line in `options.txt` so the
/// game loads the skin pack on next launch.  Our pack is inserted at the front
/// so it takes priority over vanilla textures.
fn enable_resource_pack(instance_dir: &std::path::Path, pack_file: &str) {
    let options_path = instance_dir.join("options.txt");
    let entry = format!("\"file/{pack_file}\"");
    let mut lines: Vec<String> = Vec::new();
    let mut found = false;
    let mut already_enabled = false;
    if let Ok(text) = std::fs::read_to_string(&options_path) {
        for line in text.lines() {
            if line.starts_with("resourcePacks:") {
                found = true;
                let value = &line["resourcePacks:".len()..];
                if value.contains(&entry) {
                    already_enabled = true;
                    lines.push(line.to_string());
                } else {
                    let inner = value.trim_start_matches('[').trim_end_matches(']');
                    let new_value = if inner.is_empty() {
                        format!("[{entry}]")
                    } else {
                        format!("[{entry},{inner}]")
                    };
                    lines.push(format!("resourcePacks:{new_value}"));
                }
            } else {
                lines.push(line.to_string());
            }
        }
    }
    if !found {
        lines.push(format!("resourcePacks:[{entry}]"));
    }
    if !already_enabled || !found {
        crate::fsutil::fs_best_effort("write", &options_path, std::fs::write(&options_path, lines.join("\n")));
    }
}

/// Remove `"file/<pack>"` from the `resourcePacks` line in `options.txt`.
fn disable_resource_pack(instance_dir: &std::path::Path, pack_file: &str) {
    let options_path = instance_dir.join("options.txt");
    let entry = format!("\"file/{pack_file}\"");
    let Ok(text) = std::fs::read_to_string(&options_path) else { return };
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with("resourcePacks:") {
            let value = &line["resourcePacks:".len()..];
            let inner = value.trim_start_matches('[').trim_end_matches(']');
            let kept: Vec<&str> = inner
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && *s != entry)
                .collect();
            if kept.is_empty() {
                lines.push("resourcePacks:[]".to_string());
            } else {
                lines.push(format!("resourcePacks:[{}]", kept.join(",")));
            }
        } else {
            lines.push(line.to_string());
        }
    }
    crate::fsutil::fs_best_effort("write", &options_path, std::fs::write(&options_path, lines.join("\n")));
}

// ---------------------------------------------------------------------------
// Classpath 解析
// ---------------------------------------------------------------------------

/// 缺了它们游戏必然起不来：Fabric / Quilt / Forge 本体、LWJGL，以及 Mojang、
/// Mixin 等基础库。缺失这些时应该直接报「依赖不完整」，而不是让游戏崩在
/// 模组入口点里。
const BASE_LIBRARY_PREFIXES: &[&str] = &[
    "org.lwjgl:",
    "com.mojang:",
    "net.fabricmc:",
    "org.quiltmc:",
    "net.minecraftforge:",
    "net.neoforged:",
    "org.spongepowered:",
];

/// 这些库直接来自官方仓库、从不在本地被改写（LWJGL / Mojang / Fabric / Quilt /
/// Mixin），可以放心拿版本 json 里的 sha1、size 做校验。
/// 注意 Forge/NeoForge 不在其中：它们的 processor 产物与 maven 原件不同。
const VERIFIABLE_LIBRARY_PREFIXES: &[&str] = &[
    "org.lwjgl:",
    "com.mojang:",
    "net.fabricmc:",
    "org.quiltmc:",
    "org.spongepowered:",
];

fn is_verifiable_library(name: &str) -> bool {
    VERIFIABLE_LIBRARY_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn is_base_library(name: &str) -> bool {
    BASE_LIBRARY_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// 一条 classpath 依赖：坐标 + 落盘路径 + 版本 json 里的校验信息。
pub(crate) struct ClasspathEntry {
    pub name: String,
    pub path: PathBuf,
    /// 版本 json 提供的期望 sha1 / 大小；没有时跳过对应校验。
    pub sha1: Option<String>,
    pub size: Option<u64>,
}

/// 依赖文件是否可用；不可用时给出原因（用于报错文案与自检报告）。
pub(crate) fn entry_state(e: &ClasspathEntry) -> Result<(), &'static str> {
    let len = match std::fs::metadata(&e.path) {
        Ok(m) => m.len(),
        Err(_) => return Err("文件缺失"),
    };
    if len == 0 {
        return Err("文件为空");
    }
    // 只对「内容必然与仓库一致」的库做严格校验。损坏的 jar 大小可能正常，但里面的
    // 类加载不到——这正是「模组启动时崩溃」最隐蔽的来源，日志里只会看到
    // ClassNotFoundException。其它依赖只查存在性，避免每次启动读几百 MB。
    if is_verifiable_library(&e.name) {
        if let Some(sz) = e.size {
            if len != sz {
                return Err("文件大小不符（下载不完整）");
            }
        }
        if let Some(want) = &e.sha1 {
            match crate::util::file_sha1(&e.path) {
                Some(got) if got.eq_ignore_ascii_case(want) => {}
                Some(_) => return Err("内容校验失败（文件已损坏）"),
                None => return Err("文件无法读取"),
            }
        }
    }
    Ok(())
}

/// 由版本 json 推导 classpath 条目。路径推导必须与安装期（`install.rs`）保持一致，
/// 否则会「装了却找不到」。
///
/// 去重规则：按 `group:artifact:classifier` 保留最高版本，**classifier 必须进 key**。
/// 例：MC 26.2 的 `org.lwjgl:lwjgl:3.4.1` 只列了 `:unsafe`（类 jar，含
/// `org.lwjgl.Version`）与 `:natives-*`（只有 DLL）两条，按 group:artifact 去重会把
/// `:unsafe` 丢掉，classpath 上只剩 DLL jar → `org.lwjgl.*` 全部 ClassNotFound，
/// Fabric 把它报成「某个模组在启动时崩溃」。
///
/// natives 条目还要过一遍平台判定：其它系统/架构的变体安装期不会下载，不能进 classpath。
pub(crate) fn resolve_classpath_entries(
    state: &AppState,
    version_json: &VersionJson,
    features: &HashMap<String, bool>,
) -> Vec<ClasspathEntry> {
    let mut best: HashMap<String, &crate::models::Library> = HashMap::new();
    for lib in &version_json.libraries {
        if !rules_allow(lib.rules.as_deref().unwrap_or(&[]), features) {
            continue;
        }
        if crate::install::is_native_entry(lib)
            && crate::install::platform_native_classifier(lib).is_none()
        {
            continue;
        }
        // group:artifact[:classifier] 作为去重键
        let classifier = lib.name.split(':').nth(3).unwrap_or("");
        let key = format!(
            "{}:{classifier}",
            lib.name.split(':').take(2).collect::<Vec<_>>().join(":")
        );
        match best.get(&key) {
            Some(existing) => {
                // 比较版本，保留更高的
                let existing_ver = existing.name.split(':').nth(2).unwrap_or("0");
                let new_ver = lib.name.split(':').nth(2).unwrap_or("0");
                if compare_versions(new_ver, existing_ver) > 0 {
                    best.insert(key, lib);
                }
            }
            None => {
                best.insert(key, lib);
            }
        }
    }

    let libs_dir = crate::paths::libraries_dir(state);
    let mut out: Vec<ClasspathEntry> = Vec::new();
    for lib in best.values() {
        // NOTE: natives jars stay on the classpath — LWJGL 3.4 loads shared
        // libraries from the classpath (`LibraryResource` + SharedLibraryLoader),
        // which is how modern versions (26.x) provide lwjgl.dll etc.
        let artifact = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref());
        let rel = artifact
            .and_then(|a| a.path.clone())
            .or_else(|| {
                crate::models::maven_to_path(&lib.name).map(|p| p.to_string_lossy().to_string())
            });
        if let Some(rel) = rel {
            // 版本 JSON 来自远端：artifact.path 必须是 Maven 相对路径，
            // 拒绝绝对路径与 .. 组件，否则 classpath 可指向库目录外加载任意 jar。
            let rel_path = std::path::Path::new(&rel);
            if rel_path.is_absolute()
                || rel_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir))
            {
                continue;
            }
            out.push(ClasspathEntry {
                name: lib.name.clone(),
                path: libs_dir.join(rel_path),
                sha1: artifact.map(|a| a.sha1.clone()).filter(|s| !s.is_empty()),
                size: artifact.map(|a| a.size).filter(|s| *s > 0),
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Argument building
// ---------------------------------------------------------------------------

pub(crate) fn features_map(custom_resolution: bool) -> HashMap<String, bool> {
    let mut m = HashMap::new();
    m.insert("is_demo_user".to_string(), false);
    m.insert("has_custom_resolution".to_string(), custom_resolution);
    m
}

/// 比较两个 Maven 版本号，返回 >0 表示 a 更新，<0 表示 b 更新，0 表示相等
fn compare_versions(a: &str, b: &str) -> i32 {
    let pa: Vec<u32> = a.split(|c: char| c == '.' || c == '-').filter_map(|s| s.parse().ok()).collect();
    let pb: Vec<u32> = b.split(|c: char| c == '.' || c == '-').filter_map(|s| s.parse().ok()).collect();
    for i in 0..pa.len().max(pb.len()) {
        let va = pa.get(i).copied().unwrap_or(0);
        let vb = pb.get(i).copied().unwrap_or(0);
        if va != vb {
            return if va > vb { 1 } else { -1 };
        }
    }
    0
}

fn build_args(ctx: &LaunchContext) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let settings = &ctx.settings;
    let instance = &ctx.instance;

    // memory — count mods for auto calculation
    let mods_dir = ctx.instance_dir.join("mods");
    let mod_count = std::fs::read_dir(&mods_dir)
        .map(|d| d.filter(|e| e.as_ref().map(|e| e.path().extension().is_some_and(|x| x == "jar")).unwrap_or(false)).count())
        .unwrap_or(0);
    let auto_mode = match instance.memory_mode.as_deref() {
        Some("auto") => true,
        Some("global") | None => settings.memory_mode == "auto",
        _ => false,
    };
    // One snapshot reused for both max and min (previously two refreshes).
    let auto_mem = if auto_mode {
        crate::settings::available_memory_mb()
            .map(|a| crate::settings::recommended_memory(a, mod_count))
    } else {
        None
    };
    let max_mem = auto_mem.map(|(max, _)| max).unwrap_or(0);
    let max_mem = if max_mem > 0 {
        max_mem
    } else {
        instance.max_memory_mb.or(Some(settings.max_memory_mb)).unwrap_or(2048).max(256)
    };
    let min_mem = settings.min_memory_mb.max(64);
    let (min_mem, _) = if let Some((_, min)) = auto_mem {
        (min, 0)
    } else {
        (min_mem, 0)
    };
    args.push(format!("-Xmx{max_mem}M"));
    args.push(format!("-Xms{min_mem}M"));
    args.push("-Duser.language=zh".into());
    args.push("-Duser.country=CN".into());

    // 皮肤站账号必须通过 authlib-injector（javaagent）接管认证，才能在线呈现皮肤/披风
    if let Some((jar, root)) = &ctx.authlib_injector {
        args.push(format!("-javaagent:{}={}", jar.display(), root));
    }

    // jvm args from json
    let mut features = features_map(ctx.resolution.is_some());
    if let Some(arguments) = &ctx.version_json.arguments {
        if let Some(jvm) = &arguments.jvm {
            for av in jvm {
                match av {
                    ArgumentValue::Str(s) => {
                        args.push(substitute(s, ctx, &mut features));
                    }
                    ArgumentValue::Rule(r) => {
                        if rules_allow(&r.rules, &features) {
                            match &r.value {
                                ArgumentValueInner::Str(s) => args.push(substitute(s, ctx, &mut features)),
                                ArgumentValueInner::List(l) => {
                                    for s in l {
                                        args.push(substitute(s, ctx, &mut features));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // legacy jvm args for < 1.13
    if ctx.version_json.arguments.is_none() {
        args.push(substitute("-Djava.library.path=${natives_directory}", ctx, &mut features));
        args.push(substitute("-Dminecraft.launcher.brand=${launcher_name}", ctx, &mut features));
        args.push(substitute("-Dminecraft.launcher.version=${launcher_version}", ctx, &mut features));
        args.push(substitute("-cp", ctx, &mut features));
        args.push(ctx.classpath.clone());
    }

    // Forge 1.17+：bootstraplauncher 从 legacyClassPath 系统属性读取模块 jar
    // 列表（fmlloader、forge universal 等），缺失时 ServiceLoader 找不到
    // BootstrapLaunchConsumer 直接 NoSuchElementException 启动失败。
    // 用主类判断（LaunchContext 未携带实例信息）。
    if ctx
        .version_json
        .main_class
        .as_deref()
        .map(|m| m.contains("bootstraplauncher"))
        .unwrap_or(false)
    {
        args.push(format!("-DlegacyClassPath={}", ctx.classpath));
        // forge 的 version.json 不带 -Djava.library.path（vanilla 才有），
        // 而 fmlearlydisplay 会在模块层里初始化 GLFW——不补这个参数
        // LWJGL 找不到 natives 根目录下的 dll，启动直接崩。
        args.push(substitute("-Djava.library.path=${natives_directory}", ctx, &mut features));
    }

    // logging config
    if let Some(logging) = &ctx.version_json.logging {
        if let Some(client) = &logging.client {
            let path = ctx.version_dir.join("log4j2.xml");
            if path.exists() {
                let arg = client.argument.replace("${path}", &path.to_string_lossy());
                args.push(arg);
            }
        }
    }

    // custom jvm args
    args.extend(crate::util::split_quoted_args(&instance.jvm_args.clone().or(Some(settings.jvm_args.clone())).unwrap_or_default()));

    // main class
    let main_class = ctx
        .version_json
        .main_class
        .clone()
        .unwrap_or_else(|| "net.minecraft.client.main.Main".into());
    args.push(main_class);

    // game args
    let mut game_args: Vec<String> = Vec::new();
    if let Some(arguments) = &ctx.version_json.arguments {
        if let Some(game) = &arguments.game {
            for av in game {
                match av {
                    ArgumentValue::Str(s) => game_args.push(substitute(s, ctx, &mut features)),
                    ArgumentValue::Rule(r) => {
                        if rules_allow(&r.rules, &features) {
                            match &r.value {
                                ArgumentValueInner::Str(s) => game_args.push(substitute(s, ctx, &mut features)),
                                ArgumentValueInner::List(l) => {
                                    for s in l {
                                        game_args.push(substitute(s, ctx, &mut features));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(legacy) = &ctx.version_json.minecraft_arguments {
        game_args.extend(crate::util::split_quoted_args(legacy).into_iter().map(|s| substitute(&s, ctx, &mut features)));
    }
    let extra_game_args = ctx
        .instance
        .game_args
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&settings.game_args);
    game_args.extend(crate::util::split_quoted_args(extra_game_args));

    // quick play: directly join a singleplayer world (Minecraft 1.20.2+)
    if let Some(world) = &ctx.world {
        if supports_quick_play(&ctx.instance.mc_version) {
            args.push("--quickPlaySingleplayer".into());
            args.push(world.clone());
        }
    }

    // quick play: directly join a multiplayer server
    if let Some(server) = &ctx.server {
        if supports_quick_play(&ctx.instance.mc_version) {
            args.push("--quickPlayMultiplayer".into());
            args.push(server.clone());
        } else {
            // 1.20.2 之前的版本使用 --server / --port 参数
            let (host, port) = split_host_port(server);
            args.push("--server".into());
            args.push(host);
            args.push("--port".into());
            args.push(port.to_string());
        }
    }

    // 旧安装器生成的 version.json 可能把 vanilla 参数整组写了两遍，
    // ModLauncher 会直接报 MultipleArgumentsForOptionException（gameDir 重复）。
    // 只在确实检测到重复 --username 时按选项去重，避免影响正常参数。
    if game_args.iter().filter(|a| a.as_str() == "--username").count() > 1 {
        let mut seen = std::collections::HashSet::new();
        let mut deduped: Vec<String> = Vec::with_capacity(game_args.len());
        let mut i = 0;
        while i < game_args.len() {
            let cur = game_args[i].clone();
            if cur.starts_with("--") && !seen.insert(cur.clone()) {
                i += 1;
                if i < game_args.len() && !game_args[i].starts_with('-') {
                    i += 1;
                }
                continue;
            }
            deduped.push(cur);
            i += 1;
        }
        game_args = deduped;
    }

    args.extend(game_args);
    args
}

/// 把 "host"、"host:port" 或 "[ipv6]:port" 拆成 (host, port)，默认 25565
fn split_host_port(addr: &str) -> (String, u16) {
    if addr.starts_with('[') {
        if let Some(end) = addr.find(']') {
            let host = addr[1..end].to_string();
            let port = addr[end + 1..]
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(25565);
            return (host, port);
        }
    }
    if let Some(idx) = addr.rfind(':') {
        let (h, p) = addr.split_at(idx);
        if let Ok(port) = p[1..].parse::<u16>() {
            return (h.to_string(), port);
        }
    }
    (addr.to_string(), 25565)
}

/// Minecraft added quick-play (`--quickPlaySingleplayer`) in 1.20.2.
fn supports_quick_play(mc_version: &str) -> bool {
    let nums: Vec<u32> = mc_version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    match nums.as_slice() {
        [1, 20, minor, ..] => minor >= &2,
        [1, major, ..] => major >= &21,
        [major, ..] => major >= &2,
        _ => false,
    }
}

fn substitute(input: &str, ctx: &LaunchContext, features: &mut HashMap<String, bool>) -> String {
    let mut s = input.to_string();
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("natives_directory".into(), ctx.natives_dir.to_string_lossy().to_string());
    vars.insert("launcher_name".into(), "QookiX-Launcher".into());
    vars.insert("launcher_version".into(), env!("CARGO_PKG_VERSION").into());
    vars.insert("classpath".into(), ctx.classpath.clone());
    vars.insert("library_directory".into(), ctx.libraries_dir.to_string_lossy().to_string());
    // Forge 1.17+ 的模块路径参数（-p）用 ${classpath_separator} 拼接多个 jar，
    // 缺失时整串会被 Java 当作单个路径解析，直接 InvalidPathException 启动失败。
    vars.insert(
        "classpath_separator".into(),
        if cfg!(windows) { ";" } else { ":" }.into(),
    );
    vars.insert("version_name".into(), ctx.instance.id.clone());
    vars.insert("version_type".into(), "release".into());
    vars.insert("assets_root".into(), ctx.assets_dir.to_string_lossy().to_string());
    vars.insert("game_assets".into(), ctx.assets_dir.to_string_lossy().to_string());
    vars.insert("game_directory".into(), ctx.instance_dir.to_string_lossy().to_string());
    vars.insert("auth_player_name".into(), ctx.account.username.clone());
    vars.insert("auth_uuid".into(), ctx.account.uuid.replace('-', ""));
    vars.insert("auth_access_token".into(), ctx.account.access_token.clone());
    vars.insert("user_type".into(), ctx.account.user_type.clone());
    vars.insert("user_properties".into(), ctx.account.user_properties.clone());
    vars.insert("clientid".into(), ctx.settings.ms_client_id.clone());
    vars.insert("auth_xuid".into(), "0".into());
    if let Some((w, h)) = ctx.resolution {
        vars.insert("resolution_width".into(), w.to_string());
        vars.insert("resolution_height".into(), h.to_string());
    }
    if let Some(idx) = &ctx.version_json.asset_index {
        vars.insert("assets_index_name".into(), idx.id.clone());
        vars.insert("assets_root_legacy".into(), ctx.assets_dir.join("virtual").join("legacy").to_string_lossy().to_string());
    }
    for (k, v) in &vars {
        s = s.replace(&format!("${{{k}}}"), v);
    }
    // handle ${path} and ${prompt} leftovers generically
    s = s.replace("${path}", "");
    let _ = features;
    s
}

pub fn emit_progress(app: &tauri::AppHandle, instance_id: &str, task_id: u64, step: &str, progress: u8) {
    let _ = app.emit("launch://progress", LaunchProgress { instance_id, task_id, step, progress });
}

pub fn emit_state(app: &tauri::AppHandle, instance_id: &str, task_id: u64, state: LaunchState, pid: u32, code: Option<i32>) {
    let _ = app.emit(
        "launch://state",
        LaunchStateEvent { instance_id, task_id, state, pid, code },
    );
}

// ---------------------------------------------------------------------------
// 崩溃诊断
// ---------------------------------------------------------------------------

pub use crate::crash::CrashDiagnosis;

/// 取目录中最近被修改且文件名匹配 `pred` 的文件
fn newest_match(dir: &std::path::Path, pred: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !pred(&name) { continue; }
        let meta = entry.metadata().ok()?;
        let t = meta.modified().ok()?;
        best = Some(match best {
            Some((bt, _)) if t > bt => (t, entry.path()),
            _ => (t, entry.path()),
        });
    }
    best.map(|(_, p)| p)
}

/// 日志尾部（长文件可用性优化：只取最后 `n` 行）
fn tail(text: &str, n: usize) -> String {
    text.lines().rev().take(n).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")
}

/// 崩溃诊断：在游戏进程非正常退出后，结合崩溃报告、JVM 致命错误日志与实时日志定位原因。
/// 具体的规则匹配与模组归因全部由 `crash` 模块完成，这里只负责收集证据文本。
/// 返回 `None` 表示既没有崩溃产物、也没有命中任何规则（视为正常退出，不打扰用户）。
fn diagnose_crash(
    instance_dir: &std::path::Path,
    logs_dir: &std::path::Path,
    instance_id: &str,
    code: Option<i32>,
) -> Option<CrashDiagnosis> {
    use std::fs;

    // ---- 收集崩溃产物 ----
    let crash_dir = instance_dir.join("crash-reports");
    let crash_report = newest_match(&crash_dir, |n| n.starts_with("crash-") && n.ends_with(".txt"));
    let hs_err = newest_match(instance_dir, |n| n.starts_with("hs_err_pid") && n.ends_with(".log"));

    // ---- 证据文本：崩溃报告 + JVM 致命错误 + 实时日志尾部 + latest.log ----
    let mut buf = String::new();
    if let Some(p) = &crash_report {
        if let Ok(t) = fs::read(p) {
            buf.push_str(&crate::util::decode_text(&t));
        }
    }
    if let Some(p) = &hs_err {
        if let Ok(t) = fs::read(p) {
            buf.push_str(&crate::util::decode_text(&t));
        }
    }
    let live_log = logs_dir.join(format!("{}-live.log", instance_id));
    if let Ok(t) = fs::read(&live_log) {
        buf.push_str(&tail(&crate::util::decode_text(&t), 200));
    }
    let latest_log = instance_dir.join("logs").join("latest.log");
    if let Ok(t) = fs::read(&latest_log) {
        buf.push_str(&tail(&crate::util::decode_text(&t), 300));
    }
    if buf.trim().is_empty() {
        return None;
    }

    let mut diag = crate::crash::analyze_text(&buf, code);
    diag.crash_report = crash_report.as_ref().map(|p| p.to_string_lossy().to_string());

    // 既没有崩溃产物、也没有命中任何规则：视为正常退出
    if diag.confidence == 0 && crash_report.is_none() && hs_err.is_none() {
        return None;
    }
    Some(diag)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「基础库」白名单要覆盖缺了就必然起不来的那几个坐标系；
    /// 普通第三方依赖（ASM / Guava 等）缺失只警告、不拦启动，避免误杀。
    #[test]
    fn base_library_whitelist_matches_runtime_core() {
        for name in [
            "org.lwjgl:lwjgl:3.3.1",
            "org.lwjgl:lwjgl-glfw:3.3.1:natives-windows",
            "com.mojang:brigadier:1.0.18",
            "net.fabricmc:fabric-loader:0.15.11",
            "org.quiltmc:quilt-loader:0.23.1",
            "net.minecraftforge:forge:1.20.1-47.2.0:client",
            "net.neoforged:neoforge:20.4.237:universal",
            "org.spongepowered:mixin:0.8.5",
        ] {
            assert!(is_base_library(name), "{name} 应视作基础库");
        }
        for name in [
            "org.ow2.asm:asm:9.6",
            "com.google.guava:guava:32.1.2-jre",
            "org.apache.commons:commons-lang3:3.12.0",
        ] {
            assert!(!is_base_library(name), "{name} 不应视作基础库");
        }
    }
}
