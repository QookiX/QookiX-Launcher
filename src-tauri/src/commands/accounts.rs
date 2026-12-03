use crate::accounts;
use crate::state::AppState;
use serde_json::Value;
use tauri::State;

// Accounts
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_accounts(state: State<AppState>) -> Result<Vec<Value>, String> {
    Ok(accounts::load_accounts(&state)
        .into_iter()
        .map(|a| a.public_value())
        .collect())
}

#[tauri::command]
pub fn login_offline(
    state: State<AppState>,
    username: String,
    uuid: Option<String>,
) -> Result<Value, String> {
    Ok(accounts::create_offline(&state, &username, uuid.as_deref())?.public_value())
}

#[tauri::command]
pub async fn login_ms_start(state: State<'_, AppState>) -> Result<Value, String> {
    accounts::ms_start(&state).await
}

#[tauri::command]
pub async fn login_ms_poll(state: State<'_, AppState>) -> Result<Value, String> {
    let acc = accounts::ms_poll(&state).await?;
    Ok(acc.public_value())
}

#[tauri::command]
pub fn logout_account(state: State<AppState>, uuid: String) -> Result<(), String> {
    accounts::remove_account(&state, &uuid)
}

