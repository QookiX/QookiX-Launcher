//! 许愿整合包本地历史：清单 + 对话消息，随时恢复继续修改。
//! 存储在启动器数据目录的 wish_history.json，最多保留 50 条。

use crate::state::AppState;
use crate::wish_pack::{WishChatMessage, WishPack};
use serde::{Deserialize, Serialize};
use tauri::State;

const MAX_ITEMS: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishHistoryItem {
    pub id: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub name: String,
    pub mc: String,
    pub loader: String,
    pub prompt: String,
    pub pack: WishPack,
    #[serde(default)]
    pub messages: Vec<WishChatMessage>,
    #[serde(default)]
    pub instance_id: Option<String>,
    /// 自动检查记录：从实例详情返回许愿页后要能接着看、接着修
    #[serde(default)]
    pub fix_log: Vec<String>,
}

fn path(state: &AppState) -> std::path::PathBuf {
    state.root.join("wish_history.json")
}

static HISTORY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn history_guard() -> std::sync::MutexGuard<'static, ()> {
    HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_all(state: &AppState) -> Result<Vec<WishHistoryItem>, String> {
    let p = path(state);
    let bytes = match std::fs::read(&p) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("读取历史失败: {e}")),
    };
    serde_json::from_slice::<Vec<WishHistoryItem>>(&bytes).map_err(|e| {
        let backup = p.with_extension("json.corrupt");
        let _ = std::fs::write(&backup, &bytes);
        format!("历史文件损坏（已备份到 {}）: {e}", backup.display())
    })
}

fn write_all(state: &AppState, mut items: Vec<WishHistoryItem>) -> Result<(), String> {
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items.truncate(MAX_ITEMS);
    let bytes = serde_json::to_vec_pretty(&items).map_err(|e| e.to_string())?;
    let p = path(state);
    crate::fsutil::atomic_write(&p, &bytes).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn wish_history_list(state: State<'_, AppState>) -> Result<Vec<WishHistoryItem>, String> {
    let _guard = history_guard();
    read_all(&state)
}

#[tauri::command]
pub fn wish_history_save(state: State<'_, AppState>, item: WishHistoryItem) -> Result<(), String> {
    let _guard = history_guard();
    let mut items = read_all(&state)?;
    if let Some(existing) = items.iter_mut().find(|x| x.id == item.id) {
        *existing = item;
    } else {
        items.push(item);
    }
    write_all(&state, items)
}

#[tauri::command]
pub fn wish_history_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let _guard = history_guard();
    let items = read_all(&state)?.into_iter().filter(|x| x.id != id).collect();
    write_all(&state, items)
}

#[tauri::command]
pub fn wish_history_clear(state: State<'_, AppState>) -> Result<(), String> {
    let _guard = history_guard();
    write_all(&state, Vec::new())
}
