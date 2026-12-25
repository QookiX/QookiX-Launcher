//! 内容批量更新前快照与一键回滚。
//! 快照存放在 `instances/<id>/content-snapshots/<kind>/<snapshot_id>/`。

use crate::models::InstalledContent;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_SNAPSHOTS_PER_KIND: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub record: InstalledContent,
    pub disk_filename: String,
    pub backed_up_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentSnapshotManifest {
    pub id: String,
    pub created_at: u64,
    pub kind: String,
    pub entries: Vec<SnapshotEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotItemSummary {
    pub name: String,
    pub version: Option<String>,
    pub filename: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContentSnapshotMeta {
    pub id: String,
    pub created_at: u64,
    pub kind: String,
    pub count: usize,
    pub items: Vec<SnapshotItemSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RollbackResult {
    pub restored_count: usize,
    pub snapshot_id: String,
}

fn snapshots_root(state: &AppState, instance_id: &str, kind: &str) -> PathBuf {
    state
        .instances_dir()
        .join(instance_id)
        .join("content-snapshots")
        .join(kind)
}

fn content_dir(state: &AppState, instance_id: &str, kind: &str) -> PathBuf {
    state
        .instances_dir()
        .join(instance_id)
        .join(crate::modrinth::kind_folder(kind))
}

fn to_meta(manifest: &ContentSnapshotManifest) -> ContentSnapshotMeta {
    ContentSnapshotMeta {
        id: manifest.id.clone(),
        created_at: manifest.created_at,
        kind: manifest.kind.clone(),
        count: manifest.entries.len(),
        items: manifest
            .entries
            .iter()
            .map(|e| SnapshotItemSummary {
                name: e
                    .record
                    .name
                    .clone()
                    .unwrap_or_else(|| e.record.filename.clone()),
                version: e.record.version.clone(),
                filename: e.record.filename.clone(),
            })
            .collect(),
    }
}

fn prune_old_snapshots(root: &Path) {
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let manifest_path = path.join("manifest.json");
            let data = fs::read_to_string(&manifest_path).ok()?;
            let manifest: ContentSnapshotManifest = serde_json::from_str(&data).ok()?;
            Some((manifest.created_at, path))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_dir) in dirs.into_iter().skip(MAX_SNAPSHOTS_PER_KIND) {
        let _ = fs::remove_dir_all(old_dir);
    }
}

pub fn create_snapshot(
    state: &AppState,
    instance_id: &str,
    kind: &str,
    filenames: Vec<String>,
) -> Result<ContentSnapshotMeta, String> {
    if filenames.is_empty() {
        return Err("没有需要创建快照的内容".into());
    }
    let _files = state.jobs.reserve_game_files(instance_id)?;
    let instance = crate::instances::get_instance(state, instance_id)?;
    let records = crate::instances::into_content_records(instance, kind);
    let src_dir = content_dir(state, instance_id, kind);
    if !src_dir.is_dir() {
        return Err("内容目录不存在".into());
    }

    let created_at = crate::util::now_secs();
    let id = format!("{}-{}", created_at, &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let root = snapshots_root(state, instance_id, kind);
    let snap_dir = root.join(&id);
    let files_dir = snap_dir.join("files");
    fs::create_dir_all(&files_dir).map_err(|e| format!("创建快照目录失败: {e}"))?;

    let mut entries = Vec::new();
    for (idx, filename) in filenames.iter().enumerate() {
        if !crate::fsutil::is_safe_filename(filename) {
            continue;
        }
        let Some(record) = records.iter().find(|r| r.filename == *filename) else {
            continue;
        };
        let active = src_dir.join(filename);
        let disabled = src_dir.join(format!("{filename}.disabled"));
        let (disk_path, disk_filename) = if active.is_file() {
            (active, filename.clone())
        } else if disabled.is_file() {
            (disabled, format!("{filename}.disabled"))
        } else {
            continue;
        };

        let backed_up_file = format!("{idx}_{disk_filename}");
        let dst = files_dir.join(&backed_up_file);
        if let Err(e) = fs::copy(&disk_path, &dst) {
            let _ = fs::remove_dir_all(&snap_dir);
            return Err(format!("备份旧文件 {disk_filename} 失败: {e}"));
        }
        entries.push(SnapshotEntry {
            record: record.clone(),
            disk_filename,
            backed_up_file,
        });
    }

    if entries.is_empty() {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err("未找到可备份的本地内容文件".into());
    }

    let manifest = ContentSnapshotManifest {
        id: id.clone(),
        created_at,
        kind: kind.to_string(),
        entries,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    if let Err(e) = fs::write(snap_dir.join("manifest.json"), json) {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err(format!("写入快照清单失败: {e}"));
    }

    prune_old_snapshots(&root);
    Ok(to_meta(&manifest))
}

pub fn list_snapshots(
    state: &AppState,
    instance_id: &str,
    kind: &str,
) -> Result<Vec<ContentSnapshotMeta>, String> {
    let root = snapshots_root(state, instance_id, kind);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let rd = fs::read_dir(&root).map_err(|e| format!("读取快照目录失败: {e}"))?;
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let manifest_path = path.join("manifest.json");
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<ContentSnapshotManifest>(&raw) else {
            continue;
        };
        out.push(to_meta(&manifest));
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

pub fn rollback_snapshot(
    state: &AppState,
    instance_id: &str,
    kind: &str,
    snapshot_id: &str,
) -> Result<RollbackResult, String> {
    if !crate::fsutil::is_safe_filename(snapshot_id) {
        return Err("非法的快照 ID".into());
    }
    let _files = state.jobs.reserve_game_files(instance_id)?;
    let snap_dir = snapshots_root(state, instance_id, kind).join(snapshot_id);
    let manifest_raw = fs::read_to_string(snap_dir.join("manifest.json"))
        .map_err(|e| format!("读取快照清单失败: {e}"))?;
    let manifest: ContentSnapshotManifest =
        serde_json::from_str(&manifest_raw).map_err(|e| format!("解析快照清单失败: {e}"))?;
    let target_dir = content_dir(state, instance_id, kind);
    fs::create_dir_all(&target_dir).map_err(|e| format!("创建内容目录失败: {e}"))?;

    let files_dir = snap_dir.join("files");
    for entry in &manifest.entries {
        // 清单是磁盘上的 JSON，可能被篡改：所有参与路径拼接的字段都必须先校验。
        if !crate::fsutil::is_safe_filename(&entry.backed_up_file)
            || !crate::fsutil::is_safe_filename(&entry.disk_filename)
            || !crate::fsutil::is_safe_filename(&entry.record.filename)
        {
            return Err("快照清单包含非法文件名".into());
        }
        if !files_dir.join(&entry.backed_up_file).is_file() {
            return Err(format!("快照文件缺失: {}", entry.backed_up_file));
        }
    }

    // 先把所有快照文件复制进暂存目录并校验完整性，避免在实例元数据里先提交
    // 一个磁盘上尚未恢复完成的状态。
    let staging = target_dir.join(format!(".qookix-rollback-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&staging).map_err(|e| format!("创建回滚暂存目录失败: {e}"))?;
    let mut staged: Vec<(&_, std::path::PathBuf)> = Vec::new();
    for entry in &manifest.entries {
        let src = files_dir.join(&entry.backed_up_file);
        let dst = staging.join(&entry.disk_filename);
        fs::copy(&src, &dst)
            .map_err(|e| format!("暂存回滚文件 {} 失败: {e}", entry.disk_filename))?;
        staged.push((entry, dst));
    }

    fn remove_if_exists(path: &std::path::Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("清理 {} 失败: {e}", path.display())),
        }
    }

    let mut restored_count = 0usize;
    let result = crate::instances::edit_instance(state, instance_id, |inst| {
        let list = crate::instances::content_records_mut(inst, kind);
        // 先在副本上构造最终记录；只有文件全部恢复成功才替换真实列表。
        let mut next = list.clone();
        for (entry, staged_file) in &staged {
            let current_idx = next.iter().position(|r| {
                if let (Some(pid), Some(cur_pid)) = (&entry.record.project_id, &r.project_id) {
                    r.source == entry.record.source && cur_pid == pid
                } else {
                    r.filename == entry.record.filename
                }
            });
            if let Some(idx) = current_idx {
                let cur = next[idx].clone();
                remove_if_exists(&target_dir.join(&cur.filename))?;
                remove_if_exists(&target_dir.join(format!("{}.disabled", cur.filename)))?;
                next[idx] = entry.record.clone();
            } else {
                next.push(entry.record.clone());
            }
            remove_if_exists(&target_dir.join(&entry.record.filename))?;
            remove_if_exists(&target_dir.join(format!("{}.disabled", entry.record.filename)))?;
            fs::rename(staged_file, target_dir.join(&entry.disk_filename))
                .map_err(|e| format!("恢复文件 {} 失败: {e}", entry.disk_filename))?;
            restored_count += 1;
        }
        *list = next;
        Ok(true)
    });

    // 暂存目录无论成功失败都不应残留。
    let _ = fs::remove_dir_all(&staging);
    result?;

    let _ = fs::remove_dir_all(&snap_dir);
    Ok(RollbackResult {
        restored_count,
        snapshot_id: snapshot_id.to_string(),
    })
}

pub fn delete_snapshot(
    state: &AppState,
    instance_id: &str,
    kind: &str,
    snapshot_id: &str,
) -> Result<(), String> {
    if !crate::fsutil::is_safe_filename(snapshot_id) {
        return Err("非法的快照 ID".into());
    }
    let snap_dir = snapshots_root(state, instance_id, kind).join(snapshot_id);
    if snap_dir.is_dir() {
        fs::remove_dir_all(&snap_dir).map_err(|e| format!("删除快照失败: {e}"))?;
    }
    Ok(())
}
