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
    pub steps: Vec<String>,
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

/// 自动修复：把本地崩溃诊断与已装模组发给服务端，拿回可执行的删/补动作。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishFixMod {
    pub platform: String,
    pub id: String,
    pub name: String,
}

#[derive(Serialize)]
struct WishFixReq<'a> {
    prompt: &'a str,
    mc: &'a str,
    loader: &'a str,
    crash: serde_json::Value,
    installed: Vec<WishFixMod>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishFixResult {
    #[serde(default)]
    pub remove: Vec<WishFixMod>,
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub explanation: String,
}

#[tauri::command]
pub async fn wish_fix(
    state: State<'_, AppState>,
    prompt: String,
    mc: String,
    loader: String,
    crash: serde_json::Value,
    installed: Vec<WishFixMod>,
) -> Result<WishFixResult, String> {
    let token = api::current_access_token(&state)
        .await
        .map_err(|e| if e.code == "not_logged_in" || e.status == 401 {
            "自动修复需要先登录 QookiX 账号".to_string()
        } else {
            e.message
        })?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let resp = client
        .post(format!("{WISH_BASE}/pack/wish/fix"))
        .bearer_auth(token)
        .json(&WishFixReq {
            prompt: &prompt,
            mc: &mc,
            loader: &loader,
            crash,
            installed,
        })
        .send()
        .await
        .map_err(|e| format!("连接修复服务失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("修复服务返回 {}: {}", status.as_u16(),
            body.chars().take(160).collect::<String>()));
    }
    resp.json::<WishFixResult>()
        .await
        .map_err(|e| format!("解析修复建议失败: {e}"))
}

/// 多轮调整：把当前清单和新的修改要求发给服务端，拿回增量调整后的清单。
#[derive(Serialize)]
struct WishRefineReq<'a> {
    prompt: &'a str,
    instruction: &'a str,
    name: &'a str,
    mc: &'a str,
    loader: &'a str,
    mods: Vec<WishMod>,
    keywords: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishRefineResult {
    pub pack: WishPack,
    pub reply: String,
}

#[tauri::command]
pub async fn wish_refine(
    state: State<'_, AppState>,
    prompt: String,
    instruction: String,
    pack: WishPack,
) -> Result<WishRefineResult, String> {
    let token = api::current_access_token(&state)
        .await
        .map_err(|e| if e.code == "not_logged_in" || e.status == 401 {
            "修改清单需要先登录 QookiX 账号".to_string()
        } else {
            e.message
        })?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let resp = client
        .post(format!("{WISH_BASE}/pack/wish/refine"))
        .bearer_auth(token)
        .json(&WishRefineReq {
            prompt: &prompt,
            instruction: &instruction,
            name: &pack.name,
            mc: &pack.mc,
            loader: &pack.loader,
            mods: pack.mods.clone(),
            keywords: pack.keywords.clone(),
        })
        .send()
        .await
        .map_err(|e| format!("连接修改服务失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 {
            return Err("登录已失效，请重新登录 QookiX 账号".into());
        }
        return Err(format!("修改服务返回 {}: {}", status.as_u16(),
            body.chars().take(160).collect::<String>()));
    }
    resp.json::<WishRefineResult>()
        .await
        .map_err(|e| format!("解析修改结果失败: {e}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Serialize)]
struct WishChatReq<'a> {
    question: &'a str,
    pack: &'a WishPack,
    crash_summary: &'a str,
    history: Vec<WishChatMessage>,
}

#[derive(Deserialize)]
struct WishChatResp {
    answer: String,
}

/// 带当前清单上下文的只读问答；不执行任何修改动作。
#[tauri::command]
pub async fn wish_chat(
    state: State<'_, AppState>,
    question: String,
    pack: WishPack,
    crash_summary: String,
    history: Vec<WishChatMessage>,
) -> Result<String, String> {
    let token = api::current_access_token(&state)
        .await
        .map_err(|e| if e.code == "not_logged_in" || e.status == 401 {
            "对话需要先登录 QookiX 账号".to_string()
        } else {
            e.message
        })?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let resp = client
        .post(format!("{WISH_BASE}/pack/wish/chat"))
        .bearer_auth(token)
        .json(&WishChatReq {
            question: &question,
            pack: &pack,
            crash_summary: &crash_summary,
            history,
        })
        .send()
        .await
        .map_err(|e| format!("连接对话服务失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 {
            return Err("登录已失效，请重新登录 QookiX 账号".into());
        }
        return Err(format!("对话服务返回 {}: {}", status.as_u16(),
            body.chars().take(160).collect::<String>()));
    }
    resp.json::<WishChatResp>()
        .await
        .map(|r| r.answer)
        .map_err(|e| format!("解析对话结果失败: {e}"))
}

#[derive(Serialize)]
struct WishClarifyReq<'a> {
    prompt: &'a str,
    mc: &'a str,
    loader: &'a str,
    notes: Vec<String>,
    asked: i32,
    max: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WishClarifyResp {
    #[serde(default)]
    pub need_ask: bool,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub allow_free: bool,
}

/// 生成前的需求澄清问题。只返回问题，不生成清单、不消耗生成额度。
#[tauri::command]
pub async fn wish_clarify(
    state: State<'_, AppState>,
    prompt: String,
    mc: String,
    loader: String,
    notes: Vec<String>,
    asked: i32,
    max_questions: i32,
) -> Result<WishClarifyResp, String> {
    let token = api::current_access_token(&state)
        .await
        .map_err(|e| if e.code == "not_logged_in" || e.status == 401 {
            "需求澄清需要先登录 QookiX 账号".to_string()
        } else {
            e.message
        })?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let resp = client
        .post(format!("{WISH_BASE}/pack/wish/clarify"))
        .bearer_auth(token)
        .json(&WishClarifyReq {
            prompt: &prompt,
            mc: &mc,
            loader: &loader,
            notes,
            asked,
            max: max_questions,
        })
        .send()
        .await
        .map_err(|e| format!("连接澄清服务失败: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 {
            return Err("登录已失效，请重新登录 QookiX 账号".into());
        }
        return Err(format!("澄清服务返回 {}: {}", status.as_u16(),
            body.chars().take(160).collect::<String>()));
    }
    resp.json::<WishClarifyResp>()
        .await
        .map_err(|e| format!("解析澄清结果失败: {e}"))
}
