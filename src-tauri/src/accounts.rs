use crate::models::{Account, MsFlow};
use crate::state::AppState;
use serde_json::json;

pub const MS_AUTH_SCOPE: &str = "XboxLive.SignIn XboxLive.offline_access";
pub const TOKEN_URL: &str =
    "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
pub const DEVICE_CODE_URL: &str =
    "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";

/// 认证响应统一限长解析：避免上游返回超大 body 吃满内存，兼容 204 空响应。
async fn json_response(resp: reqwest::Response) -> Result<(reqwest::StatusCode, serde_json::Value), String> {
    let status = resp.status();
    let bytes = crate::util::read_response_limited(resp, 1024 * 1024).await?;
    let value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|e| format!("认证响应 JSON 解析失败: {e}"))?
    };
    Ok((status, value))
}

/// Error code signalling that the user has not yet completed device-code auth.
/// The frontend matches this exact string rather than a fragile `includes`.
pub const ERR_AUTH_PENDING: &str = "__auth_pending__";

/// Built-in Microsoft Client ID. Injected at compile time via MS_CLIENT_ID env var.
pub const BUILTIN_MS_CLIENT_ID: &str = match option_env!("MS_CLIENT_ID") {
    Some(id) => id,
    None => "",
};

/// Resolve the effective Microsoft Client ID: user setting > built-in.
pub fn effective_ms_client_id(state: &AppState) -> Result<String, String> {
    let s = state.settings();
    let user_id = s.ms_client_id.trim();
    if !user_id.is_empty() && user_id != "00000000-0000-0000-0000-000000000000" {
        return Ok(user_id.to_string());
    }
    if !BUILTIN_MS_CLIENT_ID.is_empty() {
        return Ok(BUILTIN_MS_CLIENT_ID.to_string());
    }
    Err(crate::error_code::tagged(
        crate::error_code::code::MS_CLIENT_ID,
        "未配置 Microsoft Client ID：请在设置中填写，或用 MS_CLIENT_ID 环境变量重新构建",
    ))
}



// ---------------------------------------------------------------------------
// Offline accounts
// ---------------------------------------------------------------------------

/// Create an offline account.
///
/// `custom_uuid` 为空时按官方启动器规则生成 UUID v3 of "OfflinePlayer:<name>"
/// （同 Java 的 `nameUUIDFromBytes` with nil namespace）；非空时校验格式后采用，
/// 让用户可固定 UUID 以兼容特定存档/服务器白名单。
pub fn create_offline(state: &AppState, username: &str, custom_uuid: Option<&str>) -> Result<Account, String> {
    let name = username.trim();
    if name.is_empty() {
        return Err(crate::error_code::tagged(
            crate::error_code::code::OFFLINE_NAME_EMPTY,
            "用户名不能为空",
        ));
    }
    if name.len() > 16 {
        return Err(crate::error_code::tagged(
            crate::error_code::code::OFFLINE_NAME_LONG,
            "用户名不能超过 16 个字符",
        ));
    }
    let uuid = match custom_uuid.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(u) => uuid::Uuid::parse_str(u)
            .map(|p| p.to_string())
            .map_err(|_| crate::error_code::tagged(
                crate::error_code::code::OFFLINE_UUID_INVALID,
                "自定义 UUID 格式无效，请输入合法的 UUID（含连字符或无连字符的 32 位十六进制）",
            ))?,
        None => uuid::Uuid::new_v3(&uuid::Uuid::nil(), format!("OfflinePlayer:{name}").as_bytes()).to_string(),
    };
    let account = Account::Offline {
        uuid,
        username: name.to_string(),
        created: crate::util::now_secs(),
    };
    save_account(state, &account)?;
    Ok(account)
}

// ---------------------------------------------------------------------------
// Microsoft device-code flow
// ---------------------------------------------------------------------------

/// Step 1: request a device code. Returns the URL + code the user must visit.
pub async fn ms_start(state: &AppState) -> Result<serde_json::Value, String> {
    let client_id = effective_ms_client_id(state)?;
    let resp = state
        .client
        .post(DEVICE_CODE_URL)
        .form(&[("client_id", client_id.as_str()), ("scope", MS_AUTH_SCOPE)])
        .send()
        .await
        .map_err(|e| format!("请求设备码失败: {e}"))?;
    let (status, body) = json_response(resp).await?;
    if !status.is_success() {
        let err = body.get("error").and_then(|v| v.as_str()).unwrap_or("");
        if err == "invalid_scope" {
            return Err(
                "当前 Microsoft Client ID 不支持 XboxLive.signin 权限。\n\
                 请在设置中更换为支持 Xbox Live 登录的 Client ID（如官方启动器的 ID）"
                    .into(),
            );
        }
        return Err(format!("设备码请求失败 (HTTP {status}): {}", body));
    }
    let device_code = body
        .get("device_code")
        .and_then(|v| v.as_str())
        .ok_or("响应缺少 device_code")?
        .to_string();
    let interval = body.get("interval").and_then(|v| v.as_u64()).unwrap_or(5);
    let expires_in = body.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(900);
    let flow = MsFlow {
        device_code,
        interval,
        expires_at: crate::util::now_secs() + expires_in,
        client_id,
    };
    *state.ms_flow.lock().unwrap() = Some(flow);
    // Legacy endpoint uses "verification_url", v2.0 uses "verification_uri"
    let verification_uri = body
        .get("verification_uri")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("verification_url").and_then(|v| v.as_str()))
        .unwrap_or("https://microsoft.com/link");
    Ok(json!({
        "userCode": body.get("user_code").and_then(|v| v.as_str()).unwrap_or(""),
        "verificationUri": verification_uri,
        "expiresIn": expires_in,
    }))
}

/// Step 2: poll the token endpoint until the user authorizes.
/// Returns the new Microsoft account on success.
pub async fn ms_poll(state: &AppState) -> Result<Account, String> {
    let flow = state
        .ms_flow
        .lock()
        .unwrap()
        .clone()
        .ok_or("没有进行中的设备码登录")?;
    if crate::util::now_secs() > flow.expires_at {
        *state.ms_flow.lock().unwrap() = None;
        return Err("设备码已过期，请重新开始登录".into());
    }
    let resp = state
        .client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", flow.client_id.as_str()),
            ("device_code", flow.device_code.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("轮询失败: {e}"))?;
    let (status, body) = json_response(resp).await?;
    if !status.is_success() {
        let err = body
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        return match err {
            "authorization_pending" => Err(ERR_AUTH_PENDING.into()),
            "authorization_declined" => Err("用户拒绝了授权".into()),
            "expired_token" => Err("设备码已过期，请重新开始登录".into()),
            // The server asks us to back off; keep polling (the frontend retries
            // on ERR_AUTH_PENDING) instead of surfacing a spurious error.
            "slow_down" => Err(ERR_AUTH_PENDING.into()),
            other => Err(format!("登录失败: {other}")),
        };
    }
    let access_token = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("缺少 access_token")?
        .to_string();
    let refresh_token = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .ok_or("缺少 refresh_token")?
        .to_string();
    let expires_in = body.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(3600);

    *state.ms_flow.lock().unwrap() = None;
    let account = xbox_login(state, &access_token, &refresh_token, expires_in).await?;
    save_account(state, &account)?;
    Ok(account)
}

/// Exchange a Microsoft access token for a Minecraft profile via XBL/XSTS.
async fn xbox_login(
    state: &AppState,
    msa_token: &str,
    refresh_token: &str,
    expires_in: u64,
) -> Result<Account, String> {
    // 1. XBL authenticate
    let xbl_resp = state
        .client
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .json(&json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={msa_token}"),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }))
        .send()
        .await
        .map_err(|e| format!("XBL 认证失败: {e}"))?;
    let (xbl_status, xbl) = json_response(xbl_resp).await?;
    if !xbl_status.is_success() {
        let body_str = crate::diagnostics::redact(&serde_json::to_string(&xbl).unwrap_or_default()).0;
        return Err(format!(
            "XBL 认证失败 (HTTP {}): {}",
            xbl_status.as_u16(),
            body_str
        ));
    }
    let xbl_token = xbl
        .get("Token")
        .and_then(|v| v.as_str())
        .ok_or("XBL 响应缺少 Token")?;

    // 2. XSTS authorize
    let xsts_resp = state
        .client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .json(&json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [xbl_token],
            },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }))
        .send()
        .await
        .map_err(|e| format!("XSTS 认证失败: {e}"))?;
    let (xsts_status, xsts) = json_response(xsts_resp).await?;
    if !xsts_status.is_success() || xsts.get("XErr").is_some() {
        if let Some(err) = xsts.get("XErr").and_then(|v| v.as_str()) {
            return Err(match err {
                "2148916233" => "该账号没有 Xbox 档案，请先在 xbox.com 注册".into(),
                "2148916235" => "该账号所在地区不支持 Xbox Live".into(),
                "2148916238" => "未成年账号需要家长同意".into(),
                other => format!("XSTS 错误 {other}"),
            });
        }
        let body_str = crate::diagnostics::redact(&serde_json::to_string(&xsts).unwrap_or_default()).0;
        return Err(format!(
            "XSTS 认证失败 (HTTP {}): {}",
            xsts_status.as_u16(),
            body_str
        ));
    }
    let xsts_token = xsts
        .get("Token")
        .and_then(|v| v.as_str())
        .ok_or("XSTS 响应缺少 Token")?;
    let uhs = xsts
        .get("DisplayClaims")
        .and_then(|d| d.get("xui"))
        .and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .and_then(|o| o.get("uhs"))
        .and_then(|v| v.as_str())
        .ok_or("XSTS 响应缺少 uhs")?;

    // 3. Minecraft login
    let mc_resp = state
        .client
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .json(&json!({
            "identityToken": format!("XBL3.0 x={uhs};{xsts_token}"),
        }))
        .send()
        .await
        .map_err(|e| format!("Minecraft 登录失败: {e}"))?;
    let (mc_status, mc) = json_response(mc_resp).await?;
    if !mc_status.is_success() {
        let body_str = crate::diagnostics::redact(&serde_json::to_string(&mc).unwrap_or_default()).0;
        return Err(format!(
            "Minecraft 登录失败 (HTTP {}): {}",
            mc_status.as_u16(),
            body_str
        ));
    }
    let mc_token = mc
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            format!(
                "Minecraft 登录响应缺少 access_token (响应: {})",
                crate::diagnostics::redact(&serde_json::to_string(&mc).unwrap_or_default()).0
            )
        })?;

    // 4. profile
    let prof_resp = state
        .client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(mc_token)
        .send()
        .await
        .map_err(|e| format!("获取档案失败: {e}"))?;
    let (prof_status, profile) = json_response(prof_resp).await?;
    if !prof_status.is_success() {
        let detail = profile
            .get("errorMessage")
            .and_then(|v| v.as_str())
            .or_else(|| profile.get("error").and_then(|v| v.as_str()))
            .unwrap_or("未知错误");
        return Err(format!("获取 Minecraft 档案失败: {detail}"));
    }
    let uuid = profile
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or("该 Microsoft 账号没有购买 Minecraft (需要正版账号)")?;
    let username = profile
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Player");

    Ok(Account::Microsoft {
        uuid: uuid.to_string(),
        username: username.to_string(),
        created: crate::util::now_secs(),
        msa_refresh_token: refresh_token.to_string(),
        msa_access_token: mc_token.to_string(),
        msa_expires_at: crate::util::now_secs() + expires_in,
    })
}

/// Refresh a Microsoft account's access token (called before launching).
pub async fn refresh_microsoft(state: &AppState, account: &Account) -> Result<Account, String> {
    if !account.is_microsoft() {
        return Ok(account.clone());
    }
    let initial = snapshot_for_refresh(state, account)?;
    let lock = refresh_lock(state, account.uuid());
    let _guard = lock.lock().await;
    let (current, version) = current_for_refresh(state, account.uuid(), &initial)?;
    let Account::Microsoft {
        msa_refresh_token,
        msa_access_token: _,
        msa_expires_at,
        ..
    } = &current
    else {
        return Err("账号类型已变更，请重新选择".into());
    };
    // allow 5 min slack
    if crate::util::now_secs() + 300 < *msa_expires_at {
        return Ok(current);
    }
    let client_id = effective_ms_client_id(state)?;
    let resp = state
        .client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("refresh_token", msa_refresh_token.as_str()),
            ("scope", MS_AUTH_SCOPE),
        ])
        .send()
        .await
        .map_err(|e| format!("刷新令牌失败: {e}"))?;
    let (status, body) = json_response(resp).await?;
    if !status.is_success() {
        return Err(format!(
            "刷新令牌失败 (HTTP {status}): {}",
            body.get("error_description").and_then(|v| v.as_str()).unwrap_or("请重新登录")
        ));
    }
    let access_token = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("刷新响应缺少 access_token")?
        .to_string();
    let refresh_token = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or(msa_refresh_token)
        .to_string();
    let expires_in = body.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(3600);
    let mut new = xbox_login(state, &access_token, &refresh_token, expires_in).await?;
    if new.uuid() != current.uuid() {
        return Err("刷新得到的角色与已保存账号不匹配，请重新登录".into());
    }
    if let (Account::Microsoft { created, .. }, Account::Microsoft { created: previous, .. }) = (&mut new, current) {
        *created = previous;
    }
    crate::db::update_account(&state.db(), &new, &version)?;
    Ok(new)
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

pub fn load_accounts(state: &AppState) -> Vec<Account> {
    crate::db::list_accounts(&state.db())
}

pub fn save_account(state: &AppState, account: &Account) -> Result<(), String> {
    let conn = state.db();
    crate::db::require_persistent(&conn)?;
    crate::db::upsert_account(&conn, account)
}

pub fn remove_account(state: &AppState, uuid: &str) -> Result<(), String> {
    let conn = state.db();
    crate::db::require_persistent(&conn)?;
    crate::db::delete_account(&conn, uuid)
}

pub fn refresh_lock(state: &AppState, uuid: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    state.jobs.download_lock(state.root.join("account-refresh").join(uuid))
}

pub fn snapshot_for_refresh(state: &AppState, expected: &Account) -> Result<crate::db::AccountVersion, String> {
    let (current, version) = crate::db::account_snapshot(&state.db(), expected.uuid())?;
    if &current != expected {
        return Err("账号会话已更新，请重新选择".into());
    }
    Ok(version)
}

pub fn current_for_refresh(state: &AppState, uuid: &str, expected: &crate::db::AccountVersion) -> Result<(Account, crate::db::AccountVersion), String> {
    let (current, version) = crate::db::account_snapshot(&state.db(), uuid)?;
    if version.session != expected.session {
        return Err("账号会话已更新，请重新选择".into());
    }
    Ok((current, version))
}
