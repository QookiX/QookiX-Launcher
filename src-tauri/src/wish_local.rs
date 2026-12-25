//! 本地生成：用户填了自己的模型 key 时，整条链路都在客户端跑完。
//!
//! 全程不经过 QookiX 服务器——需求原文和 API Key 都只在本机流转。
//!
//! 代价是拿不到服务端那套版本级模组目录、互斥规则和子玩法配额，选出来的包会
//! 糙一些：候选池靠 Modrinth 实时搜索，模型只能从候选里挑。这一点很重要——
//! 如果直接让模型自由发挥，它会编出一堆不存在的 slug，装的时候全军覆没。

use crate::state::AppState;
use crate::wish_pack::{WishMod, WishPack};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tauri::State;

const DEFAULT_CAP: usize = 25;

#[derive(Deserialize)]
struct LocalPick {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct LocalPicks {
    /// 模型判断这句输入是不是整合包需求。缺省（None）按有效处理，避免误伤。
    #[serde(default)]
    valid: Option<bool>,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    picks: Vec<LocalPick>,
}

/// OpenAI 兼容的 chat/completions 地址。
///
/// 各家的 base 写法不一样，光判断 `/v1` 会踩坑：
///   - `https://api.deepseek.com`            → 补 `/v1/chat/completions`
///   - `https://api.deepseek.com/v1`         → 补 `/chat/completions`
///   - `https://open.bigmodel.cn/api/paas/v4`→ 补 `/chat/completions`（智谱是 v4）
///   - `https://dashscope.aliyuncs.com/compatible-mode/v1` → 同上
///   - 直接贴完整 `.../chat/completions`     → 原样
/// 所以判断的是「最后一段是不是 vN」，而不是写死 v1。
fn chat_url(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    if b.ends_with("/chat/completions") {
        return b.to_string();
    }
    if let Some(ver) = b.rsplit('/').next() {
        let is_version = ver.len() >= 2
            && ver.starts_with('v')
            && ver[1..].chars().all(|c| c.is_ascii_digit());
        if is_version {
            return format!("{b}/chat/completions");
        }
    }
    format!("{b}/v1/chat/completions")
}

/// 从模型回复里抠出 JSON：它经常裹在 ```json 里，或者前后带一句解释。
fn parse_picks(raw: &str) -> Option<LocalPicks> {
    let t = raw.trim();
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&t[start..=end]).ok()
}

async fn call_user_model(
    base: &str,
    key: &str,
    model: &str,
    system: &str,
    user: &str,
) -> Result<String, String> {
    let url = chat_url(base);
    let parsed = reqwest::Url::parse(&url).map_err(|_| "自定义模型接口地址无效".to_string())?;
    if parsed.scheme() != "https" {
        return Err("自定义模型接口必须使用 HTTPS，拒绝明文发送 API Key".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("自定义模型接口地址不允许包含账号密码".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(150))
        .build()
        .map_err(|e| format!("初始化请求失败: {e}"))?;
    let body = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
        "temperature": 0.2,
        "stream": false,
    });
    let resp = client
        .post(&url)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("连不上 {url}：{e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snip: String = text.chars().take(200).collect();
        return Err(match status.as_u16() {
            401 => "API Key 无效或已过期".into(),
            403 => "这个 Key 没有该模型的权限".into(),
            404 => format!("接口地址不对（{url} 返回 404）。常见填法：https://api.deepseek.com/v1"),
            429 => "你的模型额度用完或被限流了".into(),
            c => format!("模型接口返回 {c}：{snip}"),
        });
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| {
        format!(
            "模型接口返回的不是 JSON：{}",
            text.chars().take(160).collect::<String>()
        )
    })?;
    v.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "模型返回里没有 choices[0].message.content".to_string())
}

/// 用用户自己的模型在本地生成一份清单。不经过任何 QookiX 服务。
#[tauri::command]
pub async fn wish_generate_local(
    state: State<'_, AppState>,
    prompt: String,
    mc: String,
    loader: String,
    limit: Option<i32>,
) -> Result<WishPack, String> {
    let prompt = prompt.trim().to_string();
    if prompt.is_empty() {
        return Err("请先描述想要的整合包".into());
    }
    // 复用「设置 → 翻译与 AI 模型 → 自定义 API（OpenAI 兼容）」那一套配置，
    // 不再单独存一份：用户已经为翻译填过 DeepSeek/OpenAI 的地址和 Key，
    // 这里直接用，省得同一个 Key 填两遍、还容易两处不一致。
    let (base, key, model) = {
        let s = state.settings();
        if s.translate_provider != "custom" {
            return Err(
                "要用自定义 API 生成清单，请先到「设置 → 翻译与 AI 模型」把服务切到「自定义 API（OpenAI 兼容）」并填好地址和 Key"
                    .into(),
            );
        }
        (
            s.translate_api_base.trim().trim_end_matches('/').to_string(),
            s.translate_api_key.as_deref().unwrap_or("").trim().to_string(),
            s.translate_api_model.trim().to_string(),
        )
    };
    if base.is_empty() || key.is_empty() || model.is_empty() {
        return Err("设置里的自定义 API 还没填全（接口地址 / API Key / 模型名）".into());
    }
    let cap = limit.unwrap_or(DEFAULT_CAP as i32).clamp(8, 40) as usize;

    // 1) 候选池按玩法分类取，每类按下载量排序。
    //
    // 不能用需求原文去搜：Modrinth 的搜索是英文关键词匹配，中文长句丢进去返回 0 条
    // （实测「想和两个朋友联机玩轻松科技，一定要机械动力」一个结果都没有）。所以
    // 改成对每个玩法分类拉一次下载量榜，模型再从里面挑。
    //
    // storage 特意多取一些：这个分类前几位被背包整理、提示框这类客户端小工具占满，
    // 真正的存储系统（toms-storage 等）排到后面去了。
    const POOL_CATS: &[(&str, usize)] = &[
        ("technology", 15),
        ("storage", 22),
        ("optimization", 12),
        ("decoration", 12),
        ("adventure", 12),
        ("magic", 12),
        ("equipment", 12),
        ("food", 12),
        ("utility", 12),
    ];
    // 客户端小工具（背包整理、物品提示、HUD、经验球合并、搬运）在 storage/utility
    // 分类里下载量极高，会把真正的存储系统和玩法内容挤掉——实测给了 25 个 storage
    // 候选，模型选了 8 个这类工具，而玩法内容只有 3 个。
    const CLIENT_QOL: &[&str] = &[
        "mouse-tweaks",
        "clientsort",
        "inventoryhudplus",
        "shulkerboxtooltip",
        "clumps",
        "carry-on",
        "travelersbackpack",
        "inventory-profiles-next",
        "appleskin",
        "controlling",
        "toast-control",
        "better-advancements",
        "jade",
        "xaeros-minimap",
        "journeymap",
        "natures-compass",
        "explorers-compass",
        "boat-item-view",
    ];
    let mut pool: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (cat, limit) in POOL_CATS {
        let Ok(hits) = crate::modrinth::search(
            &state, "", "mod", cat, "downloads", 0, *limit, &mc, &loader,
        )
        .await
        else {
            continue;
        };
        let Some(arr) = hits.as_array() else { continue };
        for h in arr {
            let slug = h.get("slug").and_then(Value::as_str).unwrap_or("");
            if slug.is_empty() || CLIENT_QOL.contains(&slug) || !seen.insert(slug.to_string()) {
                continue;
            }
            pool.push(h.clone());
        }
    }
    if pool.is_empty() {
        return Err(format!("Modrinth 上没搜到适配 {mc} / {loader} 的候选模组"));
    }
    pool.truncate(120);

    // 2) 把候选压成紧凑清单（slug + 标题 + 分类 + 短简介），控制 token
    let mut catalog = String::new();
    for h in &pool {
        let slug = h.get("slug").and_then(Value::as_str).unwrap_or("");
        let title = h.get("title").and_then(Value::as_str).unwrap_or("");
        let cats = h
            .get("categories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let desc: String = h
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(60)
            .collect();
        catalog.push_str(&format!("- {slug} | {title} | {cats} | {desc}\n"));
    }

    let system = format!(
        "你是 Minecraft 整合包配置助手。用户会描述想要的玩法，你要从候选列表里挑出一套能装的模组。\n\
         硬性要求：\n\
         0. 先判断输入是不是整合包需求。数学题、无关问答、乱码、纯标点或数字都算无效：\n\
            valid 设为 false，reason 用一句中文说明，picks 留空。正常需求 valid 设为 true。\n\
         1. 只能从候选列表里选，slug 必须原样照抄，绝对不要自己编。\n\
         2. 总数不超过 {cap} 个。\n\
         3. 如果候选里有 jei / rei / emi，必须选一个（没有配方查看这个包没法玩）。\n\
         4. 围绕用户说的核心玩法选，不要什么都塞，要有一条主线。\n\
         5. 不要选功能重复的（比如两个存储系统、两个小地图、两个优化核心）。\n\
         6. 不要选服务端管理工具（权限、领地、经济、反作弊）。\n\
         7. 用户点名的模组必须出现在结果里，按英文名对号入座：机械动力=create、农夫乐事=farmers-delight、\n\
            新生魔艺=ars-nouveau、植物魔法=botania、通用机械=mekanism、应用能源=ae2、匠魂=tconstruct。\n\
         8. 总数尽量接近 {cap} 个，不要只给七八个。\n\
         9. jei/rei/emi 只选本体，不要选 xxx-jei-integration、xxx-rei-plugin 这类附属。\n\
         10. 优化类最多 3 个（sodium/embeddium、ferrite-core、modernfix、entityculling…挑最常用的）。\n\
         11. 背包整理、物品提示、HUD、小地图这类客户端小工具一律不要选，名额留给真正的玩法内容。\n\
         只输出 JSON，不要解释、不要 markdown 代码块：\n\
         {{\"valid\":true,\"name\":\"整合包名字（4-8 个汉字）\",\"picks\":[{{\"slug\":\"...\",\"reason\":\"十个字以内的理由\"}}]}}"
    );
    let user = format!("用户需求：{prompt}\n\n候选模组：\n{catalog}");

    // 3) 调用户自己的模型
    let raw = call_user_model(&base, &key, &model, &system, &user).await?;
    let picks = parse_picks(&raw).ok_or_else(|| {
        format!(
            "模型没有返回可用的 JSON（返回内容开头：{}）",
            raw.chars().take(120).collect::<String>()
        )
    })?;

    // 输入不是整合包需求时直接报错，别拿「1+1=?」硬凑一份清单出来
    if picks.valid == Some(false) {
        let reason = picks.reason.trim();
        return Err(if reason.is_empty() {
            "这看起来不是一条整合包需求，请描述想玩的玩法".to_string()
        } else {
            format!("{reason}。请描述想玩的玩法，例如「和两个朋友联机玩机械动力，配置一般，25 个以内」")
        });
    }

    // 4) 校验：只认候选池里真实存在的 slug，挡掉模型编造的名字
    let pool_map: HashMap<String, Value> = pool
        .iter()
        .filter_map(|h| {
            h.get("slug")
                .and_then(Value::as_str)
                .map(|s| (s.to_string(), h.clone()))
        })
        .collect();
    // slug 归一化兜底：模型常把 createaddition 写成 create-addition、把
    // farmers-delight 写成 farmersdelight，精确匹配会白白丢掉正常的模组。
    let norm = |s: &str| s.to_lowercase().replace(['-', '_'], "");
    let pool_norm: HashMap<String, Value> = pool
        .iter()
        .filter_map(|h| {
            h.get("slug")
                .and_then(Value::as_str)
                .map(|s| (norm(s), h.clone()))
        })
        .collect();
    let mut mods: Vec<WishMod> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for p in picks.picks {
        let hit = pool_map
            .get(&p.slug)
            .or_else(|| pool_norm.get(&norm(&p.slug)));
        let Some(hit) = hit else {
            dropped.push(p.slug.clone());
            continue;
        };
        mods.push(WishMod {
            platform: "modrinth".into(),
            id: p.slug.clone(),
            name_zh: hit
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name_en: String::new(),
            downloads: hit.get("downloads").and_then(Value::as_u64).unwrap_or(0) as i64,
            reason: p.reason,
            required: false,
            deps: Vec::new(),
            group: "theme".into(),
        });
    }
    if mods.is_empty() {
        return Err("模型选的模组都不在候选列表里（它自己编了名字），换个模型或重试一次".into());
    }

    let mut warnings: Vec<String> = Vec::new();
    if !dropped.is_empty() {
        warnings.push(format!(
            "已剔除 {} 个候选里不存在的模组：{}",
            dropped.len(),
            dropped.join("、")
        ));
    }
    warnings.push(
        "本地生成：没有经过服务端校验，装完请在实例页跑一次「依赖体检」".into(),
    );

    let play = mods.len();
    let ram = if play > 30 {
        8
    } else if play > 18 {
        6
    } else if play > 10 {
        4
    } else {
        3
    };
    let name = {
        let n = picks.name.trim().to_string();
        if n.is_empty() {
            "本地整合包".to_string()
        } else {
            n
        }
    };
    Ok(WishPack {
        name,
        mc,
        loader,
        difficulty: String::new(),
        mods,
        warnings,
        keywords: Vec::new(),
        steps: vec![
            "本地生成：需求与 Key 都没有离开本机".into(),
            format!("候选池 {} 个（Modrinth 实时搜索）", pool.len()),
        ],
        estimated: json!({
            "mod_count": play,
            "play_count": play,
            "ram_gb": ram,
            "download_mb": play * 5,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::{chat_url, parse_picks};

    #[test]
    fn chat_url_handles_various_bases() {
        // 只有域名：补 /v1
        assert_eq!(
            chat_url("https://api.deepseek.com"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        // 已经带版本段
        assert_eq!(
            chat_url("https://api.deepseek.com/v1"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        // 智谱是 v4，不是 v1——写死 v1 会拼出 /v4/v1/chat/completions 然后 404
        assert_eq!(
            chat_url("https://open.bigmodel.cn/api/paas/v4"),
            "https://open.bigmodel.cn/api/paas/v4/chat/completions"
        );
        // 通义 compatible-mode
        assert_eq!(
            chat_url("https://dashscope.aliyuncs.com/compatible-mode/v1"),
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
        // 直接贴完整地址
        assert_eq!(
            chat_url("https://api.deepseek.com/v1/chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        // 末尾斜杠
        assert_eq!(
            chat_url("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
    }

    #[test]
    fn parse_picks_tolerates_fences_and_chatter() {
        let raw = "好的，这是清单：\n```json\n{\"name\":\"田园\",\"picks\":[{\"slug\":\"jei\",\"reason\":\"配方\"}]}\n```\n希望你喜欢";
        let p = parse_picks(raw).expect("should parse");
        assert_eq!(p.name, "田园");
        assert_eq!(p.picks[0].slug, "jei");
    }

    #[test]
    fn parse_picks_rejects_garbage() {
        assert!(parse_picks("抱歉，我无法完成").is_none());
    }
}
