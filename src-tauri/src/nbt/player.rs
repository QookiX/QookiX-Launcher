//! 玩家数据（playerdata/<uuid>.dat）与背包读写。
//!
//! 玩家名优先用实例根目录的 `usercache.json` 本地解析（离线可用），
//! 解析不到时回退显示 UUID 短串（不联网，避免国内访问 Mojang 超时）。

use super::level;
use super::level::as_list;
use crate::state::AppState;
use fastnbt::Value;
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 玩家数据目录。
/// 26.x 起改叫 `players/`（还是 `<uuid>.dat`），老存档是 `playerdata/`，两套都认。
pub fn playerdata_dir(state: &AppState, instance_id: &str, world: &str) -> Result<PathBuf, String> {
    Ok(players_dir(&super::resolve_world(
        state,
        instance_id,
        world,
    )?))
}

/// 世界目录 → 玩家数据所在目录（优先新布局的 players/）
pub fn players_dir(world_dir: &Path) -> PathBuf {
    let modern = world_dir.join("players");
    if modern.is_dir() {
        return modern;
    }
    world_dir.join("playerdata")
}

/// 读实例根目录下的 `usercache.json`：UUID（小写）→ 玩家名
pub fn name_cache_at(instance_root: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(instance_root.join("usercache.json")) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<Json>>(&text) else {
        return HashMap::new();
    };
    let mut m = HashMap::new();
    for e in list {
        if let (Some(uuid), Some(name)) = (
            e.get("uuid").and_then(|x| x.as_str()),
            e.get("name").and_then(|x| x.as_str()),
        ) {
            m.insert(uuid.to_lowercase(), name.to_string());
        }
    }
    m
}

/// 读取 usercache.json：UUID（小写）→ 玩家名。
/// 依次尝试实例根目录、世界目录的祖父目录（手动指定的世界多半也在 `<实例>/saves/` 下）。
pub fn name_cache(
    state: &AppState,
    instance_id: &str,
    world_dir: &Path,
) -> HashMap<String, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !instance_id.is_empty() {
        candidates.push(state.instances_dir().join(instance_id));
    }
    if let Some(instance_root) = world_dir.parent().and_then(|saves| saves.parent()) {
        candidates.push(instance_root.to_path_buf());
    }
    for root in candidates {
        let m = name_cache_at(&root);
        if !m.is_empty() {
            return m;
        }
    }
    HashMap::new()
}

/// 玩家显示名：缓存里没有就退化成 UUID 前 8 位
pub fn display_name(cache: &HashMap<String, String>, uuid: &str) -> String {
    cache.get(&uuid.to_lowercase()).cloned().unwrap_or_else(|| {
        if let Some((limit, _)) = uuid.char_indices().nth(8) {
            format!("{}…", &uuid[..limit])
        } else {
            uuid.to_string()
        }
    })
}

pub fn validate_player_id(id: &str) -> Result<(), String> {
    if (id.len() == 32 || id.len() == 36) && uuid::Uuid::parse_str(id).is_ok() {
        Ok(())
    } else {
        Err("非法的玩家 UUID".into())
    }
}

fn player_id(entry: &std::fs::DirEntry) -> Result<Option<String>, String> {
    let path = entry.path();
    if path.extension().and_then(|value| value.to_str()) != Some("dat") {
        return Ok(None);
    }
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || crate::fsutil::is_link_or_reparse_point(&metadata) {
        return Err(format!(
            "跳过非普通玩家数据文件 {}",
            entry.file_name().to_string_lossy()
        ));
    }
    let id = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    validate_player_id(id).map_err(|_| {
        format!(
            "跳过文件名无效的玩家数据 {}",
            entry.file_name().to_string_lossy()
        )
    })?;
    Ok(Some(id.to_owned()))
}

/// 世界卡片用：玩家数据文件数量 + 第一个玩家名（名字查 `cache`）
pub fn first_player_with(
    cache: &HashMap<String, String>,
    world_dir: &Path,
) -> (usize, Option<String>) {
    let mut count = 0usize;
    let mut first: Option<String> = None;
    if let Ok(rd) = std::fs::read_dir(players_dir(world_dir)) {
        for e in rd.flatten() {
            let Ok(Some(id)) = player_id(&e) else {
                continue;
            };
            count += 1;
            if first.is_none() {
                first = Some(display_name(cache, &id));
            }
        }
    }
    (count, first)
}

/// 列出世界下所有玩家（playerdata/*.dat）
pub fn list_players(
    state: &AppState,
    instance_id: &str,
    world: &str,
) -> Result<(Vec<Json>, Vec<String>), String> {
    let dir = playerdata_dir(state, instance_id, world)?;
    let cache = name_cache(state, instance_id, &dir);
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        warnings.push(error.to_string());
                        continue;
                    }
                };
                let uuid = match player_id(&entry) {
                    Ok(Some(id)) => id,
                    Ok(None) => continue,
                    Err(warning) => {
                        warnings.push(warning);
                        continue;
                    }
                };
                let p = entry.path();
                let display = display_name(&cache, &uuid);
                // 顺带读一下坐标和维度，卡片上直接显示
                let (pos, dim, health) = match level::read_level(&p) {
                    Ok(d) => {
                        let pos = level::get(&d, "Pos")
                            .and_then(as_list)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| match x {
                                        Value::Double(f) => Some(*f),
                                        Value::Int(i) => Some(*i as f64),
                                        _ => None,
                                    })
                                    .collect::<Vec<f64>>()
                            })
                            .unwrap_or_default();
                        let dim = level::get_string(&d, "Dimension")
                            .or_else(|| level::get_int(&d, "Dimension").map(|i| i.to_string()));
                        let health = level::get_double(&d, "Health")
                            .or_else(|| level::get_int(&d, "Health").map(|i| i as f64));
                        (pos, dim, health)
                    }
                    Err(error) => {
                        warnings.push(format!(
                            "玩家数据 {} 无法读取: {error}",
                            entry.file_name().to_string_lossy()
                        ));
                        (Vec::new(), None, None)
                    }
                };
                out.push(json!({
                    "uuid": uuid,
                    "name": display,
                    "pos": pos,
                    "dimension": dim,
                    "health": health,
                }));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("无法读取玩家目录: {error}")),
    }
    out.sort_by(|a, b| {
        a.get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .cmp(b.get("name").and_then(|x| x.as_str()).unwrap_or(""))
    });
    Ok((out, warnings))
}

fn pos_of(d: &Value) -> Vec<f64> {
    level::get(d, "Pos")
        .and_then(as_list)
        .map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    Value::Double(f) => Some(*f),
                    Value::Int(i) => Some(*i as f64),
                    _ => None,
                })
                .collect::<Vec<f64>>()
        })
        .unwrap_or_default()
}

/// 读一个玩家的完整可编辑字段
pub fn read_player(
    state: &AppState,
    instance_id: &str,
    world: &str,
    uuid: &str,
) -> Result<Json, String> {
    validate_player_id(uuid)?;
    let p = playerdata_dir(state, instance_id, world)?.join(format!("{uuid}.dat"));
    let d = level::read_level(&p)?;
    let abilities = level::get(&d, "abilities").cloned();
    Ok(json!({
        "pos": pos_of(&d),
        "dimension": level::get_string(&d, "Dimension")
            .or_else(|| level::get_int(&d, "Dimension").map(|i| i.to_string()))
            .unwrap_or_else(|| "minecraft:overworld".into()),
        "health": level::get_double(&d, "Health").unwrap_or(20.0),
        "foodLevel": level::get_int(&d, "foodLevel").unwrap_or(20),
        "xpLevel": level::get_int(&d, "XpLevel").unwrap_or(0),
        "xpP": level::get_double(&d, "XpP").unwrap_or(0.0),
        "gameType": level::get_int(&d, "playerGameType").unwrap_or(0),
        "abilities": abilities.map(|a| json!({
            "flying": level::get_int(&a, "flying").unwrap_or(0),
            "mayfly": level::get_int(&a, "mayfly").unwrap_or(0),
        })),
    }))
}

/// 保存玩家字段修改（自动备份）。只改 patch 中出现的字段。
pub fn save_player(
    state: &AppState,
    instance_id: &str,
    world: &str,
    uuid: &str,
    patch: &Json,
) -> Result<String, String> {
    validate_player_id(uuid)?;
    let dir = playerdata_dir(state, instance_id, world)?;
    let p = dir.join(format!("{uuid}.dat"));
    let backup = super::backup::backup_file(&p)?;
    let mut d = level::read_level(&p)?;
    let map = match &mut d {
        Value::Compound(m) => m,
        _ => return Err("玩家数据根节点不是 compound".into()),
    };
    if let Some(pos) = patch.get("pos").and_then(|x| x.as_array()) {
        let arr: Vec<Value> = pos
            .iter()
            .map(|v| Value::Double(v.as_f64().unwrap_or(0.0)))
            .collect();
        map.insert("Pos".into(), Value::List(arr));
    }
    if let Some(dim) = patch.get("dimension").and_then(|x| x.as_str()) {
        map.insert("Dimension".into(), Value::String(dim.to_string()));
    }
    if let Some(h) = patch.get("health").and_then(|x| x.as_f64()) {
        map.insert("Health".into(), Value::Float(h as f32));
    }
    if let Some(f) = patch.get("foodLevel").and_then(|x| x.as_i64()) {
        map.insert("foodLevel".into(), Value::Int(f as i32));
    }
    if let Some(l) = patch.get("xpLevel").and_then(|x| x.as_i64()) {
        map.insert("XpLevel".into(), Value::Int(l as i32));
    }
    if let Some(x) = patch.get("xpP").and_then(|x| x.as_f64()) {
        map.insert("XpP".into(), Value::Float(x as f32));
    }
    if let Some(g) = patch.get("gameType").and_then(|x| x.as_i64()) {
        map.insert("playerGameType".into(), Value::Int(g as i32));
    }
    if let Some(ab) = patch.get("abilities") {
        // abilities 缺失时补一个空 compound（旧存档 / 从未飞过的玩家）
        let ab_map = match map.get_mut("abilities") {
            Some(Value::Compound(m)) => m,
            _ => {
                map.insert("abilities".into(), level::empty_compound());
                match map.get_mut("abilities") {
                    Some(Value::Compound(m)) => m,
                    _ => return Err("abilities 写入失败".into()),
                }
            }
        };
        if let Some(f) = ab.get("flying").and_then(|x| x.as_i64()) {
            ab_map.insert("flying".into(), Value::Byte(f as i8));
        }
        if let Some(m) = ab.get("mayfly").and_then(|x| x.as_i64()) {
            ab_map.insert("mayfly".into(), Value::Byte(m as i8));
        }
    }
    level::write_level(&p, &d)?;
    Ok(backup)
}

#[cfg(test)]
mod player_list_tests {
    use super::*;

    #[test]
    fn malformed_file_names_are_skipped_and_unicode_display_is_safe() {
        let fixture = tempfile::tempdir().unwrap();
        let dir = fixture.path().join("playerdata");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("甲乙丙丁戊己庚辛壬.dat"), "").unwrap();
        std::fs::write(dir.join("123e4567-e89b-12d3-a456-426614174000.dat"), "").unwrap();
        let cache = HashMap::new();
        assert_eq!(
            display_name(&cache, "甲乙丙丁戊己庚辛壬"),
            "甲乙丙丁戊己庚辛…"
        );
        assert_eq!(
            first_player_with(&cache, fixture.path()),
            (1, Some("123e4567…".into()))
        );
        assert!(validate_player_id("a-b").is_err());
    }
}
