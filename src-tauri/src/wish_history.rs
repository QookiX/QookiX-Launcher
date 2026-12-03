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

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_all(state: &AppState) -> Vec<WishHistoryItem> {
    let Ok(bytes) = std::fs::read(path(state)) else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<WishHistoryItem>>(&bytes).unwrap_or_default()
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
    Ok(read_all(&state))
}

#[tauri::command]
pub fn wish_history_save(state: State<'_, AppState>, item: WishHistoryItem) -> Result<(), String> {
    let mut items = read_all(&state);
    if let Some(existing) = items.iter_mut().find(|x| x.id == item.id) {
        *existing = item;
    } else {
        items.push(item);
    }
    write_all(&state, items)
}

#[tauri::command]
pub fn wish_history_delete(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let items = read_all(&state).into_iter().filter(|x| x.id != id).collect();
    write_all(&state, items)
}

#[tauri::command]
pub fn wish_history_clear(state: State<'_, AppState>) -> Result<(), String> {
    write_all(&state, Vec::new())
}
