//! 许愿式整合包：把自然语言需求发给翻译服务的 /pack/wish，拿回装配清单。
//! 只做"生成清单"，安装与启动预检复用现有 create_instance / install_content / launch_instance。
//!
//! 服务端要求 QookiX 登录：这里取本地 access token 随请求带上，
//! 由服务端调 /api/v1/me 校验；未登录直接给友好提示，不浪费一次生成机会。

use crate::qookix::api;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tauri::State;

/// 清单生成服务（与翻译服务同址，独立于 qookix 账号体系但需要其令牌）
const WISH_BASE: &str = "https://trans.zhayi.cc";

#[derive(Serialize)]
struct WishReq<'a> {
    prompt: &'a str,
    mc: &'a str,
    loader: &'a str,
    limit: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishMod {
    pub platform: String,
    pub id: String,
    #[serde(default)]
    pub name_zh: String,
    #[serde(default)]
    pub name_en: String,
    #[serde(default)]
    pub downloads: i64,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub deps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishPack {
    pub name: String,
    #[serde(default)]
    pub mc: String,
    #[serde(default)]
    pub loader: String,
    #[serde(default)]
    pub difficulty: String,
    #[serde(default)]
    pub mods: Vec<WishMod>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub estimated: serde_json::Value,
}

/// 服务端错误体：{"error":"daily_limit","message":"..."}，解析出来给用户看。
#[derive(Deserialize)]
struct WishErr {
    #[serde(default)]
    message: String,
}

#[tauri::command]
pub async fn wish_generate(
    state: State<'_, AppState>,
    prompt: String,
    mc: String,
    loader: String,
) -> Result<WishPack, String> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("请先描述想要的整合包".into());
    }

    // 必须先登录：没有令牌就不发请求，避免白跑一趟
    let token = api::current_access_token(&state).await.map_err(|e| {
        if e.code == "not_logged_in" || e.status == 401 {
            "许愿整合包需要先登录 QookiX 账号".to_string()
        } else {
            e.message
        }
    })?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let resp = client
        .post(format!("{WISH_BASE}/pack/wish"))
        .bearer_auth(token)
        .json(&WishReq { prompt, mc: &mc, loader: &loader, limit: 45 })
        .send()
        .await
        .map_err(|e| format!("连接服务端失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 {
            return Err("登录已失效，请重新登录 QookiX 账号".into());
        }
        if status.as_u16() == 429 {
            // 每日限量：服务端会带上具体原因
            if let Ok(e) = serde_json::from_str::<WishErr>(&body) {
                if !e.message.is_empty() {
                    return Err(e.message);
                }
            }
            return Err("今天的整合包额度已用完，明天再来".into());
        }
        let snip: String = body.chars().take(200).collect();
        return Err(format!("服务端返回 {}: {}", status.as_u16(), snip));
    }
    resp.json::<WishPack>()
        .await
        .map_err(|e| format!("解析清单失败: {e}"))
}
