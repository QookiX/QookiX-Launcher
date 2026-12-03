mod accounts;
mod archive;
mod cloud_sync;
mod commands;
mod content_inventory;
mod content_metadata;
mod content_replacement;
mod content_snapshot;
mod instance_share;
mod lan_sync;
mod crash;
mod data_root_migration;
mod db;
mod diagnostics;
mod timemachine;
mod curseforge;
mod deps;
mod download;
mod error_code;
mod fsutil;
mod image_files;

#[cfg(windows)]
pub fn commit_install_data(data: &std::path::Path, install: &std::path::Path) -> Result<(), String> {
    if unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } != 0 {
        return Err("请由原启动用户提交数据目录。安装程序本身可以单独提权。".into());
    }
    let bootstrap = settings::bootstrap_root(settings::portable_data_dir());
    settings::commit_install_data(&bootstrap, data, install)
}
mod install;
mod wish_pack;
mod wish_local;
mod wish_history;
mod instances;
mod keybinds_lang;
mod java;
mod launch;
mod maven;
mod mcmeta;
mod nbt;
mod options;
mod mcping;
mod mcmod;
mod mirror;
mod models;
mod modpack;
mod pins;
mod modrinth;
mod paths;
mod frp;
mod qookix;
mod room_pack;
mod runtime_jobs;
mod servers;
mod secret;
mod server_logs;
mod settings;
mod shimu;
mod state;
mod storage;
mod task_events;
mod terracotta;
mod translate;
mod updater;
mod util;
#[cfg(windows)]
pub mod uninstall_data;
mod world_backup;
mod yggdrasil;
mod yggdrasil_oauth;
mod cubiomes;

use state::AppState;
use std::sync::{Arc, Mutex, RwLock};
use tauri::{
    menu::{Menu, MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager,
};

/// Restore (and focus) the main window — used by the tray icon, which is the
/// only way back once the window has been hidden by the "minimize to
/// background" close behaviour.
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

// ── 托盘菜单：最近游玩 ────────────────────────────────────────────────

/// 托盘「最近游玩」最多列出几个实例（超出部分请到主界面看）
const TRAY_RECENT_LIMIT: usize = 5;

/// 菜单文本清洗：折叠换行/多余空格、把 Windows 下会被当成快捷键前缀的
/// `&` 换成全角、超长实例名截断——否则名字里一个 `&` 就能吃掉后续字符。
fn tray_label(text: &str, max_chars: usize) -> String {
    let flattened: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            '&' => '＆',
            c => c,
        })
        .collect();
    let cleaned = flattened.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = if cleaned.is_empty() {
        "未命名实例".to_string()
    } else {
        cleaned
    };
    if cleaned.chars().count() <= max_chars {
        return cleaned;
    }
    let mut cut: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// 最近游玩的实例：只算真正跑过的（有 last_played）且已安装的，按时间倒序。
fn recent_instances(app: &tauri::AppHandle, limit: usize) -> Vec<crate::models::Instance> {
    let state = app.state::<AppState>();
    let mut list: Vec<_> = crate::instances::load_instances(&state)
        .into_iter()
        .filter(|i| i.installed && i.last_played.is_some())
        .collect();
    list.sort_by(|a, b| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)));
    list.truncate(limit);
    list
}

/// 构建托盘菜单：显示主窗口 / 最近游玩前 N 个实例 / 退出。
/// 实例列表为空时只保留前后两项，不显示空标题。
fn build_tray_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let recent = recent_instances(app, TRAY_RECENT_LIMIT);
    // 托盘是原生菜单，不随 WebView 的 i18n 切换，这里按设置里的语言选文案
    let english = app.try_state::<AppState>()
        .map(|s| s.settings().language.to_lowercase().starts_with("en"))
        .unwrap_or(false);
    let (show, recent_title, quit) = if english {
        ("Show Launcher", "Recently played", "Quit QookiX Launcher")
    } else {
        ("显示主窗口", "最近游玩", "退出 QookiX Launcher")
    };
    let mut builder = MenuBuilder::new(app)
        .item(&MenuItemBuilder::with_id("show", show).build(app)?);

    if !recent.is_empty() {
        builder = builder.separator().item(
            &MenuItemBuilder::with_id("recent_header", recent_title)
                .enabled(false)
                .build(app)?,
        );
        for (idx, inst) in recent.iter().enumerate() {
            let label = format!("{}. {}", idx + 1, tray_label(&inst.name, 32));
            // id 形如 recent:<instanceId>，点击时按 id 直接启动对应实例
            let item = MenuItemBuilder::with_id(format!("recent:{}", inst.id), label).build(app)?;
            builder = builder.item(&item);
        }
    }

    builder
        .separator()
        .item(&MenuItemBuilder::with_id("quit", quit).build(app)?)
        .build()
}

/// 重建并替换托盘菜单。实例的游玩顺序、名称或存在性变化后调用
/// （游戏启动成功、实例改名/删除时）。失败只记日志，不影响主流程。
pub(crate) fn refresh_tray_menu(app: &tauri::AppHandle) {
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    match build_tray_menu(app) {
        Ok(menu) => {
            if let Err(e) = tray.set_menu(Some(menu)) {
                eprintln!("[tray] 更新菜单失败: {e}");
            }
        }
        Err(e) => eprintln!("[tray] 构建菜单失败: {e}"),
    }
}

/// 托盘里点了某个「最近游玩」实例：先把窗口叫回前台（启动进度卡、失败
/// 提示都在窗口里），再走与主界面完全相同的启动流程。
fn launch_instance_from_tray(app: &tauri::AppHandle, instance_id: &str) {
    show_main_window(app);
    let app = app.clone();
    let instance_id = instance_id.to_string();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let result =
            crate::commands::launch_instance(app.clone(), state, instance_id.clone(), None, None)
                .await;
        match result {
            // 启动成功后 last_played 已更新，刷新菜单让顺序保持正确
            Ok(_) => refresh_tray_menu(&app),
            Err(e) => {
                eprintln!("[tray] 启动实例 {instance_id} 失败: {e}");
                let _ = app.emit(
                    "tray://launch-failed",
                    serde_json::json!({ "instanceId": instance_id, "message": e }),
                );
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // ── Linux Wayland: WebKitGTK dmabuf 渲染器在 explicit-sync 合成器
    //    （umbriel / 较新 wlroots）上触发 Gdk Error 71 协议违规崩溃。
    //    回退到 SHM 渲染避免崩溃；代价是 CPU 拷贝、略感不丝滑。
    //    仅当用户未手动设置时才覆盖，尊重用户显式选择。（Issue #2）
    #[cfg(target_os = "linux")]
    if std::env::var("WAYLAND_DISPLAY").is_ok()
        && std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").is_err()
    {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    // QOOKIX_DATA_DIR：调试时指向空目录可模拟全新用户（优先级最高）
    //
    // 便携模式：exe 同目录放一个 portable.txt（内容随意），数据全部落在
    // <exe 目录>\data，不碰 %APPDATA%。复制整个文件夹即可带走配置与实例。
    let portable_root = settings::portable_data_dir();
    let portable = portable_root.is_some();
    let bootstrap = settings::bootstrap_root(portable_root);
    let _bootstrap_lock = data_root_migration::open_bootstrap(&bootstrap)
        .map_err(|error| eprintln!("无法协调数据目录迁移: {error}"))
        .ok();
    let root = settings::configured_data_dir(&bootstrap).unwrap_or(bootstrap);
    let _ = settings::ensure_layout(&root);
    let fresh = !db::db_path(&root).exists();
    // 应用数据库（SQLite）：打不开时退化为内存库（应用可用但本次不持久化）
    let conn = match db::initialize(&root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[db] 无法打开数据库，退化为内存模式: {e}");
            db::open_in_memory().expect("内存数据库也打不开")
        }
    };
    let loaded = settings::load_settings(&root, &conn, fresh);
    let proxy_mode = loaded.proxy_mode.clone();
    let proxy = loaded.proxy.clone();
    // 拾木空间登录态：在 root 被 move 进 AppState 之前读盘
    secret::migrate_saved_sessions(&root);
    let shimu_auth = shimu::load_saved(&root);
    // LittleSkin OAuth2 待校验 state：同样在 root 被 move 之前读盘
    let ygg_oauth_pending = yggdrasil_oauth::load_saved(&root);
    // QookiX 可选账号（好友 + 联机房间目录）登录态
    let qookix_auth = qookix::load_saved(&root);
    let app_state = AppState {
        root,
        settings: RwLock::new(loaded),
        db: Mutex::new(conn),
        client: settings::http_client(&proxy_mode, proxy.as_deref()),
        semaphore: Arc::new(tokio::sync::Semaphore::new(8)),
        jobs: crate::runtime_jobs::RuntimeJobs::default(),


        ms_flow: Arc::new(Mutex::new(None)),
        shimu: Mutex::new(shimu_auth),
        ygg_oauth: Mutex::new(ygg_oauth_pending),
        ygg_login: Mutex::new(crate::yggdrasil::YggLoginPending::default()),
        java_cache: Mutex::new(None),
        terracotta: Mutex::new(None),
        pending_update: Mutex::new(crate::updater::UpdateCache::default()),
        lan_sync: Mutex::new(None),
        qookix: Mutex::new(qookix_auth),
        qookix_refresh: tokio::sync::Mutex::new(()),
    };

    // 单实例锁按「应用标识符（+版本）」命名，同机只能开一个。
    // 便携版刻意不注册：这样能复制出第二份、各用一份账号互测好友与房间目录。
    let mut builder = tauri::Builder::default();
    if !portable {
        // single-instance 必须最先注册：二次唤起（如 qookix:// 链接）时把
        // 参数转发给已运行实例，而不是开出第二个窗口。
        // 转发方式：deep-link 的 JS 端 onOpenUrl 监听 "deep-link://new-url"
        // 事件（载荷为 URL 字符串数组，见 tauri-plugin-deep-link 源码），
        // 从二次实例的 argv 中取出 qookix:// 链接原样重发该事件即可。
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            println!("[single-instance] second_launch");
            // 官方范式：交给 deep-link 插件处理 argv——它自己找出 qookix://
            // 链接、更新内部状态并 emit 一次 deep-link://new-url。
            // （此前手写 emit 与之重复，导致同一链接被处理多次、实例连开三次）
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                app.deep_link().handle_cli_arguments(args.iter());
            }
            // 无论是否带链接，二次启动都把已有窗口拉到前台
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }));
    }
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            // 许愿式整合包：自然语言 → 装配清单；崩溃后的可执行修复建议
            wish_pack::wish_generate,
            wish_local::wish_generate_local,
            wish_pack::wish_quota,
            wish_pack::wish_fix,
            wish_pack::wish_refine,
            wish_pack::wish_chat,
            wish_pack::wish_clarify,
            wish_history::wish_history_list,
            wish_history::wish_history_save,
            wish_history::wish_history_delete,
            wish_history::wish_history_clear,
            // cloud sync
            cloud_sync::cloud_sync_status,
            cloud_sync::cloud_sync_start_auth,
            cloud_sync::cloud_sync_poll_auth,
            cloud_sync::cloud_sync_disconnect,
            cloud_sync::cloud_sync_init_repo,
            cloud_sync::cloud_sync_world_info,
            cloud_sync::cloud_sync_list_all,
            cloud_sync::cloud_sync_upload,
            cloud_sync::cloud_sync_restore,
            cloud_sync::cloud_sync_delete,
            // 时光机（独立仓库的截图回顾）
            timemachine::timemachine_status,
            timemachine::timemachine_init_repo,
            timemachine::timemachine_capture,
            timemachine::timemachine_running_instances,
            timemachine::timemachine_list,
            timemachine::timemachine_list_all,
            timemachine::timemachine_snapshots,
            timemachine::timemachine_delete,
            timemachine::timemachine_delete_shot,
            timemachine::timemachine_flush,
            timemachine::timemachine_shot_log,
            timemachine::timemachine_download,
            timemachine::timemachine_set_config,
            timemachine::timemachine_local_shots,
            cloud_sync::cloud_sync_set_auto,
            cloud_sync::cloud_sync_set_keep,
            // 局域网同步
            commands::lan_sync::lan_sync_start,
            commands::lan_sync::lan_sync_stop,
            commands::lan_sync::lan_sync_status,
            commands::lan_sync::lan_sync_pick_ip,
            commands::lan_sync::lan_local_ip,
            // nbt 存档编辑
            commands::nbt_list_worlds,
            commands::nbt_open_world,
            commands::nbt_validate_world_patch,
            commands::nbt_save_world,
            commands::nbt_tree_view,
            commands::nbt_list_players,
            commands::nbt_read_player,
            commands::nbt_save_player,
            commands::nbt_read_inventory,
            commands::nbt_save_item,
            commands::nbt_set_node,
            commands::nbt_delete_node,
            commands::nbt_can_edit,
            commands::nbt_list_backups,
            commands::nbt_restore_backup,
            commands::nbt_delete_backup,
            commands::nbt_list_chunks,
            commands::nbt_read_chunk,
            commands::nbt_set_chunk_node,
            commands::nbt_delete_chunk_node,
            commands::nbt_map_bounds,
            commands::nbt_render_map,
            // options.txt 按键绑定
            commands::options_list_keybinds,
            commands::options_set_keybinds,
            // 按键动作中文名（读客户端与模组语言文件）
            commands::keybind_action_labels,
            // settings & java
            commands::get_settings,
            commands::set_settings,
            commands::resolve_close_request,
            // 自定义主页布局文件（数据目录下的 home.json）
            commands::home_layout_read,
            commands::home_layout_save,
            commands::home_layout_reset,
            commands::list_mirrors,
            commands::test_mirror,
            commands::list_content_mirrors,
            commands::test_content_mirror,
            commands::test_proxy,
            commands::log_debug,
            // 开发者工具：程序化打开 DevTools（F12 由前端开关控制是否调用）
            commands::open_devtools,
            commands::change_data_dir,
            commands::data_root_migration_error,
            commands::cancel_failed_data_root_migration,
            commands::reveal_data_dir,
            commands::auto_detect_memory,
            commands::detect_java,
            commands::download_java,
            commands::recommend_java,
            // versions
            commands::get_version_manifest,
            commands::get_loader_versions,
            // instances
            commands::list_instances,
            commands::get_instance_info,
            commands::create_instance,
            commands::update_instance_settings,
            commands::delete_instance,
            commands::list_instance_groups,
            commands::create_instance_group,
            commands::rename_instance_group,
            commands::delete_instance_group,
            commands::reorder_instance_groups,
            commands::install_game,
            commands::cancel_install,
            commands::launch_instance,
            commands::stop_game,
            commands::is_game_running,
            commands::open_instance_folder,
            commands::list_instance_folders,
            commands::list_instance_files,
            commands::list_instance_dir,
            commands::read_instance_file,
            commands::read_launch_log,
            commands::write_instance_file,
            commands::create_instance_entry,
            commands::delete_instance_path,
            commands::rename_instance_path,
            commands::reveal_instance_path,
            commands::reveal_path,
            commands::import_modpack,
            commands::import_instance_image,
            commands::import_background_image,
            commands::scan_minecraft_import,
            commands::estimate_download,
            commands::estimate_import,
            commands::import_minecraft_folder,
            // accounts
            commands::list_accounts,
            commands::login_offline,
            commands::login_ms_start,
            commands::login_ms_poll,
            commands::logout_account,
            // browse & content（Modrinth / CurseForge 搜索 + 安装 + 依赖体检）
            commands::browse,
            commands::project_versions,
            commands::curseforge_categories,
            commands::project_info,
            commands::project_dependencies,
            commands::mc_wiki_url,
            commands::install_content,
            commands::uninstall_content,
            commands::list_content,
            commands::reconcile_content,
            commands::identify_content,
            commands::import_local_file,
            commands::toggle_content_enabled,
            commands::check_dependencies,
            commands::check_updates,
            commands::resolve_missing_mods,
            commands::resolve_dependency_tree,
            commands::is_mod_installed,
            commands::list_installed_mod_ids,
            commands::save_text_file,
            commands::extract_game_icons,
            // 翻译（Mod 描述 / 名称 / 正文 互译）
            commands::translate_mod_descriptions,
            commands::translate_mod_names,
            commands::translate_project_body,
            commands::report_translation_stale,
            commands::report_translation_quality,
            commands::clear_translation_cache,
            commands::test_translate_api,
            // 外置登录（Yggdrasil 第三方验证服务器）
            yggdrasil::yggdrasil_login,
            yggdrasil::yggdrasil_add_account,
            yggdrasil::yggdrasil_textures,
            // LittleSkin OAuth2（Yggdrasil Connect）：授权码流登录皮肤站账号
            yggdrasil_oauth::yggdrasil_oauth_config,
            yggdrasil_oauth::yggdrasil_set_credentials,
            yggdrasil_oauth::yggdrasil_oauth_start,
            yggdrasil_oauth::yggdrasil_oauth_poll,
            yggdrasil_oauth::yggdrasil_oauth_cancel,
            yggdrasil_oauth::yggdrasil_oauth_complete,
            yggdrasil_oauth::yggdrasil_oauth_add_account,
            // 拾木空间（www.mcimg.com）OAuth 登录 + 开放 API
            shimu::shimu_config,
            shimu::shimu_set_credentials,
            shimu::shimu_oauth_start,
            shimu::shimu_oauth_complete,
            shimu::shimu_status,
            shimu::shimu_user_info,
            shimu::shimu_logout,
            shimu::shimu_upload_skin,
            shimu::shimu_list_posts,
            shimu::shimu_categories,
            shimu::shimu_post_detail,
            shimu::shimu_hot_posts,
            shimu::shimu_featured_posts,
            shimu::shimu_my_collects,
            shimu::shimu_check_entitlement,
            shimu::shimu_purchase_download,
            shimu::shimu_my_orders,
            shimu::shimu_download_file,
            // world backups / playtime / instance share（导入导出整合包）
            commands::list_world_backups,
            commands::create_world_backup,
            commands::restore_world_backup,
            commands::delete_world_backup,
            commands::playtime_stats,
            commands::play_sessions,
            commands::export_instance_pack,
            commands::export_preview,
            commands::import_instance_pack,
            commands::identify_manual_mods,
            // 诊断中心
            commands::collect_diagnostics,
            commands::save_diagnostics_report,
            commands::list_diagnostics_reports,
            commands::read_diagnostics_report,
            commands::delete_diagnostics_report,
            // skins
            commands::list_skins,
            commands::read_skin_data_url,
            commands::save_skin_from_data,
            commands::download_skin_from_url,
            commands::delete_skin,
            commands::fetch_player_skin,
            commands::fetch_image_data_url,
            commands::fetch_player_capes,
            commands::apply_skin_to_account,
            commands::apply_cape_to_account,
            commands::apply_skin_offline,
            commands::get_offline_skin,
            // multiplayer servers
            commands::list_servers,
            commands::ping_mc_server,
            // hosted game servers
            commands::list_hosted_servers,
            commands::get_hosted_server,
            commands::create_hosted_server,
            commands::update_hosted_server,
            commands::delete_hosted_server,
            commands::install_hosted_server_core,
            commands::start_hosted_server,
            commands::stop_hosted_server,
            commands::is_hosted_server_running,
            commands::read_hosted_server_log,
            commands::open_hosted_server_folder,
            commands::reveal_hosted_server_path,
            commands::list_hosted_server_folders,
            commands::list_hosted_server_files,
            commands::list_hosted_server_dir,
            commands::read_hosted_server_file,
            commands::write_hosted_server_file,
            commands::list_hosted_server_config_files,
            // terracotta (陶瓦联机)
            terracotta::terracotta_detect,
            terracotta::terracotta_download,
            terracotta::terracotta_launch,
            terracotta::terracotta_stop,
            terracotta::terracotta_status,
            terracotta::terracotta_create_room,
            terracotta::terracotta_join_room,
            terracotta::terracotta_leave,
            // storage
            commands::get_storage_stats,
            commands::refresh_storage_stats,
            commands::clear_cache,
            // crash analysis
            commands::list_crash_logs,
            commands::analyze_crash_log,
            commands::ai_analyze_crash,
            commands::submit_crash_ai_feedback,
            commands::get_crash_report_content,
            // pinned items (首页 / 侧边栏)
            commands::get_pins,
            commands::set_pins,
            // news
            commands::fetch_news,
            // app self-update (dynamic update source)
            commands::apply_update,
            commands::create_content_snapshot,
            commands::list_content_snapshots,
            commands::rollback_content_snapshot,
            commands::delete_content_snapshot,
            updater::check_for_update,
            updater::download_update,
            updater::apply_app_update,
            updater::fetch_changelog,
            // toolbox (工具箱：种子查询)
            commands::toolbox_query_biome,
            commands::toolbox_biome_table,
            commands::toolbox_query_structures,
            commands::toolbox_slime_chunk,
            commands::toolbox_query_biome_map,
            commands::toolbox_world_spawn,
            commands::toolbox_surface_height,
            commands::toolbox_read_world_info,
            // toolbox (工具箱：投影预览)
            commands::schematic_preview_open,
            commands::schematic_preview_list_instance_files,
            commands::schematic_preview_read_chunk,
            commands::schematic_preview_block_info,
            commands::schematic_preview_close,
            commands::copy_file_to_instance_schematics,
            commands::schematic_extract_resources,
            // toolbox (工具箱：材质包预览)
            commands::resourcepack_open,
            commands::resourcepack_texture,
            commands::resourcepack_text,
            commands::resourcepack_close,
            commands::resourcepack_list_instance_packs,
            // QookiX 账号（可选）：好友 + 陶瓦联机房间目录
            qookix::qookix_status,
            qookix::qookix_service_status,
            qookix::qookix_login,
            qookix::qookix_login_2fa,
            qookix::qookix_register,
            qookix::qookix_register_policy,
            qookix::qookix_resend_verification,
            qookix::qookix_forgot_password,
            qookix::qookix_logout,
            qookix::qookix_me,
            qookix::qookix_update_nickname,
            qookix::qookix_bind_mc,
            qookix::qookix_unbind_mc,
            qookix::qookix_change_email,
            qookix::qookix_change_password,
            qookix::qookix_2fa_status,
            qookix::qookix_2fa_setup,
            qookix::qookix_2fa_enable,
            qookix::qookix_2fa_disable,
            qookix::qookix_user_profiles,
            qookix::qookix_search_users,
            qookix::qookix_friends,
            qookix::qookix_requests,
            qookix::qookix_send_friend_request,
            qookix::qookix_respond_request,
            qookix::qookix_remove_friend,
            qookix::qookix_blocks,
            qookix::qookix_set_block,
            qookix::qookix_rooms,
            qookix::qookix_public_rooms,
            qookix::qookix_room_detail,
            qookix::qookix_share_room,
            qookix::qookix_stop_share,
            qookix::qookix_invite,
            qookix::qookix_invites,
            qookix::qookix_accept_invite,
            qookix::qookix_decline_invite,
            qookix::qookix_report_room,
            qookix::qookix_notifications,
            // 配置云同步
            qookix::qookix_sync_upload,
            qookix::qookix_sync_download,
            qookix::qookix_kv_get,
            qookix::qookix_kv_put,
            // 联机环境清单（预检）
            // 皮肤托管
            qookix::qookix_my_skin,
            qookix::qookix_upload_skin,
            qookix::qookix_clear_skin,
            qookix::qookix_skins,
            room_pack::qookix_pack_manifest,
            room_pack::qookix_compare_pack,
            room_pack::qookix_pack_serve,
            room_pack::qookix_pack_stop_serve,
            room_pack::qookix_pack_pull,
            // 内网穿透（frp）
            frp::frp_login_start,
            frp::frp_login_poll,
            frp::frp_status,
            frp::frp_tunnels,
            frp::frp_start,
            frp::frp_stop,
            frp::frp_logout,
            frp::frp_local_list,
            frp::frp_local_save,
            frp::frp_local_delete,
            frp::frp_local_start,
            frp::frp_logs,
        ])
        .on_window_event(|window, event| {
            use tauri::WindowEvent;
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                let behavior = {
                    let s = state.settings();
                    s.close_behavior.clone()
                };
                match behavior.as_str() {
                    // keep the app running (hidden) instead of quitting
                    "minimize" => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    // 每次询问：拦下关闭，交给前端弹窗让用户选择
                    // （前端选完再调用 resolve_close_request 执行并写回设置）
                    "ask" => {
                        api.prevent_close();
                        let _ = app.emit("app://close-requested", ());
                    }
                    // "quit"（或未知值）：放行，窗口关闭后进程退出
                    _ => {
                        // 退出前关掉房间目录条目并结束陶瓦进程
                        crate::qookix::cleanup_on_exit(app);
                    }
                }
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            let root = app.state::<AppState>().root.clone();
            // Allow the asset protocol to serve any file under the launcher's
            // data root (game icons, instance/pack icons, skins, ...). The
            // static `assetProtocol.scope` in tauri.conf.json cannot express a
            // runtime/custom `data_dir` (its `$APPDATA/**` maps to the
            // identifier-based app dir, not `...\QookiX-Launcher`), which used
            // to make `convertFileSrc` images fail with HTTP 403. Extend the
            // scope at runtime so icons load regardless of the data location.
            let _ = app.asset_protocol_scope().allow_directory(&root, true);
            let runtimes = root.join("runtimes");
            tauri::async_runtime::spawn(async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                // Reuse the persisted cache instead of rescanning on every start.
                let cache_root = root.clone();
                let cache_runtimes = runtimes.clone();
                let (ts, detected) = tokio::task::spawn_blocking(move || {
                    crate::java::cached_detect(&cache_root, &cache_runtimes, now, false)
                })
                .await
                .unwrap_or_else(|_| (now, Vec::new()));
                let state = handle.state::<AppState>();
                *state.java_cache.lock().unwrap() = Some((ts, detected));
            });

            // QookiX 可选账号：登录后由后台循环负责在线心跳、通知与好友刷新
            crate::qookix::start_background(app.handle().clone());

            // System tray: when the close behaviour is set to "minimize to
            // background" the window is only hidden, so without a tray icon the
            // user has no way to bring it back. Left click opens the menu,
            // double click restores the window directly.
            // 菜单内容随「最近游玩」变化，统一由 build_tray_menu/refresh_tray_menu 生成。
            let menu = build_tray_menu(app.handle())?;

            let _ = TrayIconBuilder::with_id("main")
                .icon(tauri::include_image!("icons/32x32.png"))
                .tooltip("QookiX Launcher")
                .menu(&menu)
                .on_menu_event(|app, event| {
                    let id = event.id().as_ref();
                    match id {
                        "show" => show_main_window(app),
                        "quit" => {
                            crate::qookix::cleanup_on_exit(app);
                            app.exit(0)
                        }
                        other => {
                            if let Some(instance_id) = other.strip_prefix("recent:") {
                                launch_instance_from_tray(app, instance_id);
                            }
                        }
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    // Left click is reserved for the menu; double click restores.
                    if let TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .build(app.handle());

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, event| {
            // Covers every exit path (window close, tray "quit", and the
            // close-confirmation dialog's resolve_close_request -> app.exit).
            // The Windows Job Object already kills orphaned frpc processes;
            // this makes the same guarantee on other platforms too.
            if let tauri::RunEvent::Exit = event {
                crate::frp::cleanup();
            }
        });
}

#[cfg(test)]
mod smoke {
    use crate::models::{maven_to_path, LoaderMetaEntry, VersionManifest, VersionJson};

    #[tokio::test]
    async fn mojang_manifest_and_version_json_parse() {
        let client = crate::settings::http_client("system", None);
        let url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
        let text = crate::download::get_text(&client, url).await.unwrap_or_else(|e| {
            panic!("fetch failed: {e}");
        });
        let manifest: VersionManifest = serde_json::from_str(&text).unwrap_or_else(|e| {
            panic!("manifest json parse failed: {e} at pos {}", e.line());
        });
        assert!(manifest.versions.len() > 100, "manifest too small");
        let entry = manifest.versions.iter().find(|v| v.id == "1.20.1").expect("1.20.1 missing");
        let version: VersionJson =
            crate::download::get_json(&client, &entry.url).await.expect("version json failed");
        assert_eq!(version.id, "1.20.1");
        assert!(version.libraries.len() > 10);
        assert!(version.asset_index.is_some());
        assert!(version.downloads.client.is_some());
        // modern natives come as separate `...:natives-<os>` entries。
        // 注意：按「当前平台可解析出分类器」来找条目——硬编码 natives-windows
        // 会让 macOS/Linux runner 的 CI 必挂（那个条目没有本平台的分类器）。
        let native = version
            .libraries
            .iter()
            .find(|l| {
                l.name.contains("natives-")
                    && crate::install::platform_native_classifier(l).is_some()
            })
            .expect("no natives entries applicable to this platform");
        assert!(crate::install::is_native_entry(native));
        assert!(crate::install::platform_native_classifier(native).is_some());
    }

    #[tokio::test]
    async fn fabric_meta_parses() {
        let client = crate::settings::http_client("system", None);
        let entry: LoaderMetaEntry = crate::download::get_json(
            &client,
            "https://meta.fabricmc.net/v2/versions/loader/1.20.1/0.15.11",
        )
        .await
        .expect("fabric meta fetch failed");
        assert!(entry.launcher_meta.main_class.is_some());
        assert!(entry.launcher_meta.libraries.is_some());
    }

    #[test]
    fn maven_path_maps() {
        let p = maven_to_path("net.fabricmc:fabric-loader:0.15.11").unwrap();
        assert_eq!(
            p.to_string_lossy().replace('\\', "/"),
            "net/fabricmc/fabric-loader/0.15.11/fabric-loader-0.15.11.jar"
        );
        let p2 = maven_to_path("org.lwjgl:lwjgl:3.3.1:natives-windows").unwrap();
        assert!(p2.to_string_lossy().ends_with("lwjgl-3.3.1-natives-windows.jar"));
    }

    #[test]
    fn maven_path_rejects_traversal() {
        // 恶意 maven 坐标不得拼出逃出 libraries_dir 的路径（路径穿越防护）
        for bad in [
            "..:evil:1.0",                   // group = ..
            "com.evil:evil:1.0:../../pwned", // classifier 含 .. 与 /
            "com.evil:evil:../pwned:1.0",    // version 含 /
            "com.evil:evil:1.0:x/y",         // classifier 含 /
            "com.evil:evil:1.0:x\\y",        // classifier 含反斜杠
            ":evil:1.0",                     // 空 group
            "com.evil::1.0",                 // 空 artifact
        ] {
            assert!(maven_to_path(bad).is_none(), "应拒绝恶意坐标: {bad}");
        }
        // 合法坐标仍正常解析
        assert!(maven_to_path("net.fabricmc:fabric-loader:0.15.11").is_some());
    }

    #[test]
    fn java_detection_report() {
        let found = crate::java::detect_java(None, None);
        eprintln!("=== detected {} Java installations ===", found.len());
        for j in &found {
            eprintln!("  {} | Java {} | {} | {}", j.vendor, j.version, j.arch, j.path);
        }
        assert!(!found.is_empty(), "expected at least one Java on this machine");
    }

    #[test]
    fn unsafe_classifier_is_regular_library() {
        use crate::models::Library;
        // `:unsafe` (and any non-natives classifier) is a normal classpath jar
        let unsafe_lib = Library {
            name: "org.lwjgl:lwjgl:3.4.1:unsafe".into(),
            url: None,
            downloads: None,
            rules: None,
            natives: None,
            extract: None,
        };
        assert!(
            !crate::install::is_native_entry(&unsafe_lib),
            ":unsafe must NOT be treated as a native entry"
        );
        let native_lib = Library {
            name: "org.lwjgl:lwjgl:3.4.1:natives-windows".into(),
            url: None,
            downloads: None,
            rules: None,
            natives: None,
            extract: None,
        };
        assert!(crate::install::is_native_entry(&native_lib));
        let p = crate::models::maven_to_path("org.lwjgl:lwjgl:3.4.1:unsafe").unwrap();
        assert!(p.to_string_lossy().ends_with("lwjgl-3.4.1-unsafe.jar"));
    }

    #[test]
    fn natives_args_normalized_like_pcl() {
        use crate::models::{ArgumentValue, Arguments, ArgumentValueInner, ArgumentRule, VersionJson};
        let mut vj = VersionJson {
            id: "t".into(),
            kind: "release".into(),
            main_class: Some("x".into()),
            minecraft_arguments: None,
            arguments: Some(Arguments {
                game: None,
                jvm: Some(vec![
                    ArgumentValue::Str("-Djava.library.path=${natives_directory}/java".into()),
                    ArgumentValue::Str("-Djna.tmpdir=${natives_directory}/jna".into()),
                    ArgumentValue::Str("-Dorg.lwjgl.system.SharedLibraryExtractPath=${natives_directory}/lwjgl".into()),
                    ArgumentValue::Str("-Dio.netty.native.workdir=${natives_directory}/netty".into()),
                    ArgumentValue::Str("-Xmx2G".into()),
                    ArgumentValue::Rule(ArgumentRule {
                        rules: vec![],
                        value: ArgumentValueInner::Str("-Djava.library.path=${natives_directory}/java".into()),
                    }),
                ]),
            }),
            asset_index: None,
            downloads: Default::default(),
            libraries: vec![],
            logging: None,
            inherits_from: None,
            java_version: None,
        };
        crate::install::normalize_natives_args(&mut vj);
        let jvm = vj.arguments.unwrap().jvm.unwrap();
        assert!(matches!(&jvm[0], ArgumentValue::Str(x) if x == "-Djava.library.path=${natives_directory}"));
        assert!(matches!(&jvm[1], ArgumentValue::Str(x) if x == "-Djna.tmpdir=${natives_directory}"));
        assert!(matches!(&jvm[2], ArgumentValue::Str(x) if x == "-Dorg.lwjgl.system.SharedLibraryExtractPath=${natives_directory}"));
        assert!(matches!(&jvm[3], ArgumentValue::Str(x) if x == "-Dio.netty.native.workdir=${natives_directory}"));
        assert!(matches!(&jvm[4], ArgumentValue::Str(x) if x == "-Xmx2G"));
        // rule-wrapped args normalized too
        match &jvm[5] {
            ArgumentValue::Rule(r) => match &r.value {
                ArgumentValueInner::Str(sv) => assert_eq!(sv, "-Djava.library.path=${natives_directory}"),
                _ => panic!("expected string value"),
            },
            _ => panic!("expected rule"),
        }
    }

    #[tokio::test]
    async fn fabric_patch_builds_valid_version_json() {
        use crate::models::{Instance, LoaderType};
        use std::sync::{Arc, Mutex, RwLock};

        let root = std::env::temp_dir().join("qookix-test-patch");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = crate::state::AppState {
            root: root.clone(),
            settings: RwLock::new(Default::default()),
            db: Mutex::new(rusqlite::Connection::open_in_memory().unwrap()),
            client: crate::settings::http_client("system", None),
            semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            jobs: crate::runtime_jobs::RuntimeJobs::default(),


            ms_flow: Arc::new(Mutex::new(None)),
            shimu: Mutex::new(crate::shimu::ShimuAuth::default()),
            ygg_oauth: Mutex::new(crate::yggdrasil_oauth::YggOauthPending::default()),
            ygg_login: Mutex::new(crate::yggdrasil::YggLoginPending::default()),
            java_cache: Mutex::new(None),
            terracotta: Mutex::new(None),
            pending_update: Mutex::new(crate::updater::UpdateCache::default()),
            lan_sync: Mutex::new(None),
            qookix: Mutex::new(crate::qookix::QookixSession::default()),
            qookix_refresh: tokio::sync::Mutex::new(()),
        };
        let instance = Instance {
            id: "test-fabric".into(),
            name: "test".into(),
            mc_version: "1.20.1".into(),
            loader: LoaderType::Fabric,
            loader_version: Some("0.15.11".into()),
            ..Default::default()
        };
        let vanilla = crate::mcmeta::fetch_version_json(&state, "1.20.1").await.unwrap();
        let patched = crate::install::fabric_patch(&state, &vanilla, &instance).await.unwrap();
        // id is stamped by patch_version; fabric_patch keeps the vanilla id
        assert_eq!(patched.id, "1.20.1");
        assert!(patched.main_class.as_deref().unwrap_or("").contains("KnotClient"));
        assert!(patched.libraries.iter().any(|l| l.name.starts_with("net.fabricmc:fabric-loader")));
        assert!(patched.libraries.iter().any(|l| l.name.contains("natives-windows")));
    }

    /// 1.18.2 使用旧式 natives 写法：同一个 maven 坐标在原版 json 里成对出现
    /// （普通构件 + 带 natives/extract 的构件）。去重曾按 name 折叠，
    /// 把带 natives 的那条丢掉，导致 ≤1.18 的 Fabric 实例启动时报
    /// 「缺少 natives 目录」。此测试锁定该回归。
    #[tokio::test]
    async fn fabric_patch_keeps_old_style_natives_entries() {
        use crate::models::{Instance, LoaderType};
        use std::sync::{Arc, Mutex, RwLock};

        let root = std::env::temp_dir().join("qookix-test-patch-1182");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = crate::state::AppState {
            root: root.clone(),
            settings: RwLock::new(Default::default()),
            db: Mutex::new(rusqlite::Connection::open_in_memory().unwrap()),
            client: crate::settings::http_client("system", None),
            semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            jobs: crate::runtime_jobs::RuntimeJobs::default(),


            ms_flow: Arc::new(Mutex::new(None)),
            shimu: Mutex::new(crate::shimu::ShimuAuth::default()),
            ygg_oauth: Mutex::new(crate::yggdrasil_oauth::YggOauthPending::default()),
            ygg_login: Mutex::new(crate::yggdrasil::YggLoginPending::default()),
            java_cache: Mutex::new(None),
            terracotta: Mutex::new(None),
            pending_update: Mutex::new(crate::updater::UpdateCache::default()),
            lan_sync: Mutex::new(None),
            qookix: Mutex::new(crate::qookix::QookixSession::default()),
            qookix_refresh: tokio::sync::Mutex::new(()),
        };
        let vanilla = crate::mcmeta::fetch_version_json(&state, "1.18.2").await.unwrap();
        let vanilla_natives = vanilla.libraries.iter().filter(|l| l.natives.is_some()).count();
        assert_eq!(vanilla_natives, 16, "1.18.2 原版应有 16 条带 natives 的库");

        let instance = Instance {
            id: "test-fabric-1182".into(),
            name: "test".into(),
            mc_version: "1.18.2".into(),
            loader: LoaderType::Fabric,
            ..Default::default()
        };
        let patched = crate::install::fabric_patch(&state, &vanilla, &instance).await.unwrap();
        let patched_natives = patched.libraries.iter().filter(|l| l.natives.is_some()).count();
        assert_eq!(
            patched_natives, vanilla_natives,
            "打补丁后不得丢失任何带 natives 的库条目"
        );
        // lwjgl 的普通构件与 natives 构件都应同时存在
        for name in ["org.lwjgl:lwjgl:3.2.2", "org.lwjgl:lwjgl-glfw:3.2.2"] {
            let cnt = patched.libraries.iter().filter(|l| l.name == name).count();
            assert_eq!(cnt, 2, "{name} 应有普通+natives 两条，实际 {cnt} 条");
        }
    }

    #[tokio::test]
    async fn modrinth_search_with_facets_works() {
        use std::sync::{Arc, Mutex, RwLock};

        let root = std::env::temp_dir().join("qookix-test-mr");
        std::fs::create_dir_all(&root).unwrap();
        let state = crate::state::AppState {
            root: root.clone(),
            settings: RwLock::new(Default::default()),
            db: Mutex::new(rusqlite::Connection::open_in_memory().unwrap()),
            client: crate::settings::http_client("system", None),
            semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            jobs: crate::runtime_jobs::RuntimeJobs::default(),


            ms_flow: Arc::new(Mutex::new(None)),
            shimu: Mutex::new(crate::shimu::ShimuAuth::default()),
            ygg_oauth: Mutex::new(crate::yggdrasil_oauth::YggOauthPending::default()),
            ygg_login: Mutex::new(crate::yggdrasil::YggLoginPending::default()),
            java_cache: Mutex::new(None),
            terracotta: Mutex::new(None),
            pending_update: Mutex::new(crate::updater::UpdateCache::default()),
            lan_sync: Mutex::new(None),
            qookix: Mutex::new(crate::qookix::QookixSession::default()),
            qookix_refresh: tokio::sync::Mutex::new(()),
        };
        // modpack type + empty query (regression for the 400 bug)
        let res = crate::modrinth::search(&state, "", "modpack", "", "relevance", 0, 20, "", "")
            .await
            .expect("modrinth search should succeed");
        let hits = res.get("hits").and_then(|h| h.as_array()).unwrap();
        assert!(!hits.is_empty(), "expected hits for modpack browse");
        // category facet too
        let res2 = crate::modrinth::search(&state, "sodium", "mod", "fabric", "relevance", 0, 5, "", "")
            .await
            .expect("modrinth search with category should succeed");
        let hits2 = res2.get("hits").and_then(|h| h.as_array()).unwrap();
        assert!(!hits2.is_empty(), "expected hits for sodium/fabric");
    }
}
