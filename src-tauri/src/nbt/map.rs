//! 区块地图：把存档里**已生成**的区块渲染成平面图。
//!
//! 与种子地图的区别：种子地图用 cubiomes 按种子推算地形，这里读的是存档里
//! 真实的区块数据——玩家实际去过、生成过的地方才有像素，没生成的区块留空。
//!
//! 四个关键点：
//! 1. **一格一格投票**，不是"取左上角那个方块"。一个像素可能覆盖几十个方块
//!    （城市、建筑、混交林），只取一个方块会让整张图像随机色块；这里对该像素
//!    覆盖的方块做多数表决，取出现最多的那种。
//! 2. **点名解码**。渲染先算采样点，只解压"采样点落在里面"的区块。
//!    缩得很小时，一个像素覆盖几十格，没必要把整个存档都解出来。
//! 3. **并行解码**。区块解压是大头（一个区块约 2ms），按 region 文件分给
//!    多个线程跑，整张全存档图从 37s 降到几秒。
//! 4. 地表列按 (维度, 区块) 缓存成 u16 方块 id（256×2 字节一个区块），
//!    平移重画不用重新解压解析。

use crate::nbt::{level, region};
use fastnbt::Value;
use serde_json::{json, Value as Json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

/// 单次渲染的最大输出边长（像素）
pub const MAX_SIDE: i32 = 512;
/// 调色板上限：0 号固定是"未生成"
const PALETTE_MAX: usize = 255;
/// 未生成 / 无数据
const UNKNOWN: u8 = 0;
/// 调色板塞满后的兜底色
const FALLBACK: [u8; 3] = [128, 128, 134];
/// 一格最多记几个候选方块（4 个槽足够抓住占比 >25% 的那一种）
const SLOTS: usize = 4;

/// 要渲染的范围：方块坐标左闭右开，`step` = 每个像素代表多少方块
#[derive(Clone, Copy)]
pub struct Rect {
    pub x0: i32,
    pub z0: i32,
    pub x1: i32,
    pub z1: i32,
    pub step: i32,
}

/// 渲染结果
pub struct MapImage {
    pub palette: Vec<[u8; 3]>,
    /// 每个像素一个调色板下标，行优先
    pub data: Vec<u8>,
    /// 左上角对应的方块坐标
    pub origin_x: i32,
    pub origin_z: i32,
    /// 每个像素代表多少方块
    pub step: i32,
    pub width: i32,
    pub height: i32,
    /// 真正画进图里的区块数
    pub rendered: usize,
    /// 视野里出现最多的方块（方块名、颜色、像素数），前端拿去做图例
    pub legend: Vec<(String, [u8; 3], usize)>,
}

// --------------------------------------------------------- 全局方块 id 表 ----

/// 方块名 ↔ u16 id ↔ 颜色。缓存里存 id 而不是字符串，
/// 一个区块 256 列只占 512 字节（存字符串要好几 KB）。
struct IdTable {
    names: Vec<String>,
    index: HashMap<String, u16>,
    colors: Vec<[u8; 3]>,
}

static IDS: LazyLock<Mutex<IdTable>> = LazyLock::new(|| Mutex::new(IdTable::default()));

impl Default for IdTable {
    fn default() -> Self {
        Self {
            // 0 号留给"空气/未知"
            names: vec![String::new()],
            index: HashMap::new(),
            colors: vec![[0, 0, 0]],
        }
    }
}

impl IdTable {
    fn intern(&mut self, id: &str) -> u16 {
        if let Some(i) = self.index.get(id) {
            return *i;
        }
        if self.names.len() >= u16::MAX as usize {
            return 0;
        }
        let idx = self.names.len() as u16;
        self.names.push(id.to_string());
        self.index.insert(id.to_string(), idx);
        self.colors.push(block_color(id));
        idx
    }
}

/// 整批登记一个区块的地表方块（一个区块只锁一次）
fn intern_surface(names: &[String]) -> Vec<u16> {
    let Ok(mut t) = IDS.lock() else {
        return vec![0; names.len()];
    };
    names
        .iter()
        .map(|n| if n.is_empty() { 0 } else { t.intern(n) })
        .collect()
}

fn id_color(id: u16) -> [u8; 3] {
    IDS.lock()
        .ok()
        .and_then(|t| t.colors.get(id as usize).copied())
        .unwrap_or(FALLBACK)
}

fn id_name(id: u16) -> String {
    IDS.lock()
        .ok()
        .and_then(|t| t.names.get(id as usize).cloned())
        .unwrap_or_default()
}

// ------------------------------------------------------------ 区块地表缓存 ----

/// 一个区块 256 列的方块 id（0 = 空气/未知），行优先
type Surface = Vec<u16>;
/// 区块坐标
type ChunkKey = (i32, i32);
/// 缓存键：世界 + 维度 + 区块坐标
///
/// 世界必须算进键里。只按 (维度, 区块) 缓存的话，从世界 A 切到世界 B 时
/// 同一片坐标会直接命中 A 的地表——地图上画的是"别的世界的地形"，
/// 点进去却提示"该区块尚未生成"，看起来就像随机生成了奇怪的地形。
type CacheKey = (Arc<PathBuf>, String, i32, i32);
/// 待解压的区块，按 region 文件分组
type RegionGroups = std::collections::BTreeMap<ChunkKey, Vec<ChunkKey>>;
type RegionMemo = Option<(ChunkKey, Option<region::RegionReader>)>;
type SurfaceCache = HashMap<CacheKey, (RegionRevision, Surface)>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct RegionRevision {
    bytes: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    identity: (u64, u64),
}

impl RegionRevision {
    fn of(reader: &region::RegionReader) -> Option<Self> {
        let metadata = reader.metadata();
        Some(Self {
            bytes: metadata.len(),
            modified: metadata.modified().ok()?,
            created: metadata.created().ok(),
            identity: reader.identity()?,
        })
    }
}

static CACHE: LazyLock<Mutex<SurfaceCache>> = LazyLock::new(Mutex::default);
const CACHE_LIMIT: usize = 60_000;

fn world_key(world_dir: &Path) -> Arc<PathBuf> {
    Arc::new(world_dir.canonicalize().unwrap_or_else(|_| world_dir.to_path_buf()))
}

pub fn invalidate(world_dir: &Path, dim: &str, cx: i32, cz: i32) {
    if let Ok(mut cache) = CACHE.lock() {
        cache.remove(&(world_key(world_dir), dim.to_string(), cx, cz));
    }
}

pub(crate) fn invalidate_world(world_dir: &Path) {
    let world = world_key(world_dir);
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|(path, _, _, _), _| *path != world);
    }
}

fn cache_get(key: &CacheKey, revision: RegionRevision) -> Option<Surface> {
    let cache = CACHE.lock().ok()?;
    let (cached_revision, surface) = cache.get(key)?;
    (*cached_revision == revision).then(|| surface.clone())
}

fn cache_put(key: CacheKey, revision: RegionRevision, surface: Surface) {
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, (revision, surface));
    }
}

// ---------------------------------------------------------------- 存档范围 ----

/// 存档里已生成区块的范围（地图打开时用来定初始视野）。
/// 除了外框，还给一个"最密集区域"的中心——存档范围常常横跨几千格
/// （跑图跑得很远），直接按外框居中会看到一大片空白。
pub fn bounds(world_dir: &Path, dim: &str) -> Result<Json, String> {
    let chunks = region::list_chunks(world_dir, dim)?;
    if chunks.is_empty() {
        return Ok(json!({ "empty": true, "chunks": 0 }));
    }
    let mut min_cx = i32::MAX;
    let mut min_cz = i32::MAX;
    let mut max_cx = i32::MIN;
    let mut max_cz = i32::MIN;
    // 32×32 区块为一桶，找区块最多的那一桶
    let mut buckets: HashMap<(i32, i32), usize> = HashMap::new();
    for c in &chunks {
        let cx = c.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let cz = c.get("cz").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        min_cx = min_cx.min(cx);
        max_cx = max_cx.max(cx);
        min_cz = min_cz.min(cz);
        max_cz = max_cz.max(cz);
        *buckets.entry((cx >> 5, cz >> 5)).or_default() += 1;
    }
    let dense = buckets
        .iter()
        .max_by_key(|(_, n)| **n)
        .map(|((bx, bz), _)| (bx * 32 + 16, bz * 32 + 16))
        .unwrap_or(((min_cx + max_cx) / 2, (min_cz + max_cz) / 2));

    Ok(json!({
        "empty": false,
        "minCx": min_cx,
        "minCz": min_cz,
        "maxCx": max_cx,
        "maxCz": max_cz,
        "chunks": chunks.len(),
        // 方块坐标：最密集区域中心
        "denseX": dense.0 * 16,
        "denseZ": dense.1 * 16,
    }))
}

// ------------------------------------------------------------------ 渲染 ----

/// 一格里的候选方块（票数从高到低不排序，出图时再扫一遍找最高票）
#[derive(Clone, Copy)]
struct Cell {
    ids: [u16; SLOTS],
    votes: [u32; SLOTS],
}

/// 投票：满了就整体减一（Misra-Gries），保证不会因为方块种类多而把大宗方块挤掉
fn vote(cell: &mut Cell, id: u16) {
    for k in 0..SLOTS {
        if cell.votes[k] > 0 && cell.ids[k] == id {
            cell.votes[k] += 1;
            return;
        }
    }
    for k in 0..SLOTS {
        if cell.votes[k] == 0 {
            cell.ids[k] = id;
            cell.votes[k] = 1;
            return;
        }
    }
    for k in 0..SLOTS {
        cell.votes[k] -= 1;
    }
}

fn winning_id(cell: &Cell) -> u16 {
    let mut best = 0usize;
    for k in 1..SLOTS {
        if cell.votes[k] > cell.votes[best] {
            best = k;
        }
    }
    if cell.votes[best] == 0 {
        0
    } else {
        cell.ids[best]
    }
}

/// 一个采样点：落在哪个区块的哪一列、投给哪个输出像素
#[derive(Clone, Copy)]
struct Sample {
    cx: i32,
    cz: i32,
    /// 区块内列号 `lz * 16 + lx`
    col: u16,
    /// 输出像素下标
    cell: u32,
}

/// 每个像素每条轴取几个采样点。
/// 一格的边长 ≤4 时全采（结果就是精确的多数表决），更大时取样估计。
fn samples_per_axis(step: i32) -> i32 {
    match step {
        s if s <= 4 => s.max(1),
        s if s <= 16 => 4,
        _ => 2,
    }
}

/// 渲染一块范围的方块（放大时 step=1，缩小时后端降采样，避免返回超大图）。
pub fn render(
    world_dir: &Path,
    dim: &str,
    rect: Rect,
    mut progress: impl FnMut(usize, usize),
) -> Result<MapImage, String> {
    let Rect { x0, z0, x1, z1, step } = rect;
    // 上限跟着前端 MAX_STEP 走：放到 256 才够"缩到最远"（1 像素 64 格）时
    // 让整屏仍落在 512 像素以内，否则请求会被下面这条尺寸检查直接打回
    let step = step.clamp(1, 256);
    let x1 = i64::from(x1).max(i64::from(x0) + 1);
    let z1 = i64::from(z1).max(i64::from(z0) + 1);
    let scale = i64::from(step);
    let width = (x1 - i64::from(x0) + scale - 1) / scale;
    let height = (z1 - i64::from(z0) + scale - 1) / scale;
    if width > i64::from(MAX_SIDE) || height > i64::from(MAX_SIDE) {
        return Err(format!("渲染范围过大（单次上限 {MAX_SIDE}×{MAX_SIDE} 像素）"));
    }
    let (width, height) = (width as i32, height as i32);
    let cells = (width * height) as usize;

    // 1) 采样点：每格均匀取 k×k 个，算清要解哪些区块
    let k = samples_per_axis(step);
    let mut samples: Vec<Sample> = Vec::with_capacity(cells * (k * k) as usize);
    let mut by_region: RegionGroups = Default::default();
    for pz in 0..height {
        for px in 0..width {
            let (bx, bz) = (i64::from(x0) + i64::from(px) * scale, i64::from(z0) + i64::from(pz) * scale);
            let cell = (pz * width + px) as u32;
            for i in 0..k {
                for j in 0..k {
                    let wx = (bx + i64::from((step * (2 * j + 1)) / (2 * k))).min(x1 - 1) as i32;
                    let wz = (bz + i64::from((step * (2 * i + 1)) / (2 * k))).min(z1 - 1) as i32;
                    let (cx, cz) = (wx >> 4, wz >> 4);
                    samples.push(Sample {
                        cx,
                        cz,
                        col: (((wz & 15) * 16 + (wx & 15)) as u16),
                        cell,
                    });
                    by_region.entry((cx >> 5, cz >> 5)).or_default().push((cx, cz));
                }
            }
        }
    }
    for list in by_region.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    // 2) 并行解压（同一个 region 文件只读一次）
    let surfaces = fetch(world_dir, dim, by_region, &mut progress);
    let rendered = surfaces.len();

    // 3) 投票：每格取出现最多的方块
    let mut tally = vec![Cell { ids: [0; SLOTS], votes: [0; SLOTS] }; cells];
    for s in &samples {
        let Some(surface) = surfaces.get(&(s.cx, s.cz)) else {
            continue;
        };
        let id = surface[s.col as usize];
        if id != 0 {
            vote(&mut tally[s.cell as usize], id);
        }
    }

    // 出图：每格取票数最高的方块 → 颜色
    let mut palette: Vec<[u8; 3]> = vec![[0, 0, 0]];
    let mut color_index: HashMap<[u8; 3], u8> = HashMap::new();
    let mut data = vec![UNKNOWN; cells];
    let mut legend: HashMap<u16, usize> = HashMap::new();
    for (i, cell) in tally.iter().enumerate() {
        let id = winning_id(cell);
        if id == 0 {
            continue;
        }
        *legend.entry(id).or_default() += 1;
        let color = id_color(id);
        let idx = match color_index.get(&color) {
            Some(i) => *i,
            None => {
                let idx = if palette.len() < PALETTE_MAX {
                    palette.push(color);
                    (palette.len() - 1) as u8
                } else {
                    if palette.len() < 256 {
                        palette.resize(256, FALLBACK);
                    }
                    255
                };
                color_index.insert(color, idx);
                idx
            }
        };
        data[i] = idx;
    }

    // 图例：视野里占像素最多的方块，前 8 种
    let mut legend: Vec<(String, [u8; 3], usize)> = legend
        .into_iter()
        .map(|(id, n)| (id_name(id), id_color(id), n))
        .collect();
    legend.sort_by_key(|l| std::cmp::Reverse(l.2));
    legend.truncate(8);

    Ok(MapImage {
        palette,
        data,
        origin_x: x0,
        origin_z: z0,
        step,
        width,
        height,
        rendered,
        legend,
    })
}

/// 按 region 文件并行解压需要的区块，返回 (cx,cz) → 地表列。
/// 结果同时写进全局缓存，平移、缩放时能直接命中。
fn fetch(
    world_dir: &Path,
    dim: &str,
    groups: RegionGroups,
    progress: &mut impl FnMut(usize, usize),
) -> HashMap<ChunkKey, Surface> {
    // 把每个 region 的区块再切成小块：小视野常常只跨 1~2 个 region 文件，
    // 按文件分线程会退化成单线程，切开才能吃满多核
    let mut items: Vec<(ChunkKey, Vec<ChunkKey>)> = Vec::new();
    for (key, list) in groups {
        for part in list.chunks(64) {
            items.push((key, part.to_vec()));
        }
    }
    // 进度按"要解多少区块"报，前端才能画出连续的进度条
    let total: usize = items.iter().map(|(_, l)| l.len()).sum();
    // 限制同时解压的区块数量。
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 4);
    let wkey = world_key(world_dir);

    let mut out: HashMap<ChunkKey, Surface> = HashMap::new();
    if threads <= 1 || items.len() <= 1 {
        let mut done = 0usize;
        let mut memo = None;
        for (key, list) in items.iter() {
            done += list.len();
            progress(done, total);
            load_region(world_dir, dim, &wkey, *key, list, &mut memo, &mut out);
        }
        return out;
    }

    // 均分给线程，各自攒一份结果再合并（省掉共享锁）
    let per = items.len().div_ceil(threads);
    let parts: Vec<Vec<(ChunkKey, Vec<ChunkKey>)>> = items.chunks(per).map(|c| c.to_vec()).collect();
    let sizes: Vec<usize> = parts
        .iter()
        .map(|p| p.iter().map(|(_, l)| l.len()).sum())
        .collect();
    let results: Vec<HashMap<ChunkKey, Surface>> = std::thread::scope(|s| {
        let handles: Vec<_> = parts
            .into_iter()
            .map(|part| {
                let wkey = &wkey;
                s.spawn(move || {
                    let mut local = HashMap::new();
                    let mut memo = None;
                    for (key, list) in part {
                        load_region(world_dir, dim, wkey, key, &list, &mut memo, &mut local);
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut done = 0usize;
    for (i, part) in results.into_iter().enumerate() {
        out.extend(part);
        done += sizes.get(i).copied().unwrap_or(0);
        progress(done.min(total), total);
    }
    out
}

/// 同一线程复用区域文件句柄及头部，只读取点名区块的扇区。
fn load_region(
    world_dir: &Path,
    dim: &str,
    world: &Arc<PathBuf>,
    (rx, rz): ChunkKey,
    list: &[ChunkKey],
    memo: &mut RegionMemo,
    out: &mut HashMap<ChunkKey, Surface>,
) {
    let group = (rx, rz);
    if memo.as_ref().map(|(key, _)| *key) != Some(group) {
        let path = region::region_dir(world_dir, dim).join(format!("r.{rx}.{rz}.mca"));
        *memo = Some((group, region::RegionReader::open(&path).ok()));
    }
    let Some((_, Some(reader))) = memo else {
        return;
    };
    let revision = RegionRevision::of(reader);
    for &(cx, cz) in list {
        if out.contains_key(&(cx, cz)) {
            continue;
        }
        let key = (Arc::clone(world), dim.to_string(), cx, cz);
        if let Some(surface) = revision.and_then(|rev| cache_get(&key, rev)) {
            out.insert((cx, cz), surface);
            continue;
        }
        let Ok(chunk) = reader.read_chunk(cx, cz) else {
            continue;
        };
        let Some(names) = surface_ids(&chunk) else {
            continue;
        };
        let ids = intern_surface(&names);
        if let Some(revision) = revision {
            cache_put(key, revision, ids.clone());
        }
        out.insert((cx, cz), ids);
    }
}

/// 一个区块 256 列的"地表方块名"：从上往下第一个非空气方块
fn surface_ids(chunk: &Value) -> Option<Vec<String>> {
    let sections = sections_of(chunk)?;
    let mut out = vec![String::new(); 256];
    let mut filled = 0usize;

    // 高处的 section 先看（地表基本在最上面那几层）
    // 注意：sections 只覆盖已生成的层，没生成的层不在列表里
    let mut order: Vec<&Value> = sections.iter().collect();
    order.sort_by_key(|s| level::get_int(s, "Y").unwrap_or(0));

    for section in order.iter().rev() {
        // 1.13+ 有调色板；1.12 及更早是 4096 个数字 ID，两条路分开取
        let modern = section_blocks(section);
        let legacy = if modern.is_none() {
            legacy_cells(section)
        } else {
            None
        };
        if modern.is_none() && legacy.is_none() {
            continue;
        }
        let (names, idx) = modern.unwrap_or_default();
        if names.len() == 1 && is_air(&names[0]) {
            continue;
        }
        for z in 0..16usize {
            for x in 0..16usize {
                let col = z * 16 + x;
                if !out[col].is_empty() {
                    continue;
                }
                for y in (0..16usize).rev() {
                    let i = (y << 8) | (z << 4) | x;
                    let name = match &legacy {
                        Some(cells) => legacy_name(cells[i]).to_string(),
                        None => match names.get(idx[i] as usize) {
                            Some(n) => n.clone(),
                            None => continue,
                        },
                    };
                    if !is_air(&name) {
                        out[col] = name;
                        filled += 1;
                        break;
                    }
                }
            }
        }
        if filled == 256 {
            break;
        }
    }
    Some(out)
}

/// 取出区块的 section 列表。
/// - 1.18+：根上直接是 `sections`
/// - 1.13~1.17：塞在 `Level` 里，键名是大写的 `Sections`
///
/// 少了这一层兼容，老存档（1.16 及以前）一个 section 都取不到，
/// 整张地图会渲染成空白。
fn sections_of(chunk: &Value) -> Option<&Vec<Value>> {
    if let Some(list) = level::get(chunk, "sections").and_then(level::as_list) {
        return Some(list);
    }
    let lv = level::get(chunk, "Level")?;
    level::get(lv, "sections")
        .or_else(|| level::get(lv, "Sections"))
        .and_then(level::as_list)
}

/// 一个 section 的调色板 + 4096 个方块的下标（顺序 `y*256 + z*16 + x`）
fn section_blocks(section: &Value) -> Option<(Vec<String>, Vec<u16>)> {
    // 1.18+：section.block_states{palette, data}
    // 1.13~1.17：section.Palette + section.BlockStates（LongArray 直接挂在这层）
    let (palette, data) = match level::get(section, "block_states") {
        Some(states) => (level::get(states, "palette")?, level::get(states, "data")),
        None => (
            level::get(section, "Palette")?,
            level::get(section, "BlockStates"),
        ),
    };
    let names: Vec<String> = level::as_list(palette)?
        .iter()
        .filter_map(|e| level::get_string(e, "Name"))
        .collect();
    if names.is_empty() {
        return None;
    }
    let mut idx = vec![0u16; 4096];
    if names.len() > 1 {
        let Value::LongArray(longs) = data? else {
            return None;
        };
        unpack_into(&mut idx, longs, names.len());
    }
    Some((names, idx))
}

/// 把打包的方块下标解到 `idx`。
///
/// 位宽从 1.16 起改过一次：1.15 及更早是**连续位流**（一项可以跨 long），
/// 1.16/1.18 是**每个 long 内部够用就截断**。两种方式的 long 数量不一样
/// （位宽 5 时分别是 320 和 342），所以直接按长度判断，不用去猜版本号。
fn unpack_into(idx: &mut [u16], longs: &fastnbt::LongArray, n: usize) {
    // 调色板超过 u16 可表示的范围时视为损坏区块，不再继续位移解析。
    if n == 0 || n > 65536 {
        return;
    }
    let bits = bits_for(n);
    let per = 64 / bits;
    let mask = (1u64 << bits) - 1;

    if longs.len() * per >= idx.len() {
        for (i, slot) in idx.iter_mut().enumerate() {
            // 数据比理论长度短（存档被截断）时按 0 处理，不整块丢掉
            let Some(v) = longs.get(i / per) else { break };
            *slot = (((*v as u64) >> ((i % per) * bits)) & mask) as u16;
        }
    } else {
        for (i, slot) in idx.iter_mut().enumerate() {
            let bit = i * bits;
            let (li, off) = (bit / 64, bit % 64);
            let Some(v) = longs.get(li) else { break };
            let mut val = (*v as u64) >> off;
            if off + bits > 64 {
                if let Some(next) = longs.get(li + 1) {
                    val |= (*next as u64) << (64 - off);
                }
            }
            *slot = (val & mask) as u16;
        }
    }
}

/// 1.12 及更早的 section：`Blocks` 是 4096 个**数字方块 ID**（BYTE，按无符号读），
/// 1.8+ 还有 `Add`（半字节数组，补第 9 位，给 256 以后的 ID 用）。
/// 这个版本没有调色板，取不到方块名。
fn legacy_cells(section: &Value) -> Option<Vec<u16>> {
    let Some(Value::ByteArray(blocks)) = level::get(section, "Blocks") else {
        return None;
    };
    if blocks.len() < 4096 {
        return None;
    }
    let add = match level::get(section, "Add") {
        Some(Value::ByteArray(a)) if a.len() >= 2048 => Some(a),
        _ => None,
    };
    let mut out = vec![0u16; 4096];
    for (i, slot) in out.iter_mut().enumerate() {
        let Some(b) = blocks.get(i) else { break };
        let mut id = *b as u8 as u16;
        if let Some(add) = add {
            let Some(v) = add.get(i / 2) else { break };
            let v = *v as u8;
            let hi = if i % 2 == 0 { v & 0x0f } else { (v >> 4) & 0x0f };
            id |= (hi as u16) << 8;
        }
        *slot = id;
    }
    Some(out)
}

/// 1.12 的方块 ID → 名字（只要名字，颜色交给 block_color 那套关键字规则）。
/// 只列会出现在**地表**的那些；认不出的给 `legacy_block`（灰调），
/// 这样老存档至少能看出地形轮廓，而不是整张空白。
fn legacy_name(id: u16) -> &'static str {
    match id {
        0 => "", // 空气
        1 => "stone",
        2 => "grass_block",
        3 => "dirt",
        4 => "cobblestone",
        5 => "oak_planks",
        7 => "bedrock",
        8 | 9 => "water",
        10 | 11 => "lava",
        12 => "sand",
        13 => "gravel",
        14 | 15 | 16 | 21 | 56 | 73 | 74 | 129 | 153 => "ore",
        17 => "oak_log",
        18 => "oak_leaves",
        20 => "glass",
        24 => "sandstone",
        31 | 175 => "short_grass",
        32 => "dead_bush",
        35 => "wool",
        39 | 40 | 99 | 100 => "mushroom",
        41 => "iron_block",
        42 => "iron_block",
        43 | 44 | 181 | 182 => "stone_slab",
        45 => "brick_block",
        48 => "mossy_cobblestone",
        49 => "obsidian",
        57 => "diamond_block",
        60 => "farmland",
        61 | 62 => "furnace",
        78 | 80 => "snow_block",
        79 => "ice",
        81 => "cactus",
        82 => "clay",
        83 => "reeds",
        87 => "netherrack",
        88 => "soul_sand",
        89 => "glowstone",
        98 => "stone_bricks",
        110 => "mycelium",
        111 => "lily_pad",
        112 | 113 | 114 => "nether_bricks",
        121 => "end_stone",
        155 | 156 => "quartz_block",
        159 | 172 => "terracotta",
        161 => "azalea_leaves",
        162 => "oak_log",
        168 | 169 => "prismarine",
        174 => "packed_ice",
        179 | 180 => "red_sandstone",
        206 => "end_stone_bricks",
        208 => "dirt_path",
        213 => "magma_block",
        214 => "nether_wart_block",
        215 => "red_nether_bricks",
        251 | 252 => "concrete",
        _ => "legacy_block",
    }
}

/// 每项占多少 bit（跟游戏一致：至少 4）
fn bits_for(n: usize) -> usize {
    let mut bits = 0;
    while bits < 16 && (1usize << bits) < n {
        bits += 1;
    }
    bits.max(4).min(16)
}

fn is_air(id: &str) -> bool {
    matches!(
        id,
        "" | "minecraft:air" | "minecraft:cave_air" | "minecraft:void_air"
    )
}

// ---------------------------------------------------------------- 上色 ----

/// 方块 → 颜色。原版方块尽量贴近游戏内地图的颜色，模组方块按关键字猜；
/// 实在猜不出的用低饱和度的稳定色，避免地图变成一片随机彩色块。
fn block_color(id: &str) -> [u8; 3] {
    let name = id.strip_prefix("minecraft:").unwrap_or(id);
    if let Some(c) = exact_color(name) {
        return c;
    }
    let has = |k: &str| name.contains(k);
    if has("water") {
        [63, 118, 228]
    } else if has("lava") || has("magma") {
        [212, 90, 18]
    } else if has("snow") || name == "powder_snow" {
        [250, 250, 255]
    } else if has("ice") {
        [160, 200, 240]
    } else if has("leaves") {
        [60, 130, 55]
    } else if has("log") || has("wood") || has("planks") || has("stem") || has("hyphae") {
        [120, 95, 60]
    } else if has("sand") {
        [219, 211, 160]
    } else if has("grass") || has("fern") || has("flower") || has("sapling") || has("crop")
        || has("vine") || has("moss")
    {
        [145, 189, 89]
    } else if has("dirt") || has("mud") || has("podzol") {
        [134, 96, 67]
    } else if has("netherrack") || has("nether_wart") {
        [112, 2, 0]
    } else if has("end_stone") {
        [219, 222, 158]
    } else if has("obsidian") {
        [30, 28, 45]
    } else if has("terracotta") || has("brick") {
        [150, 92, 70]
    } else if has("sculk") {
        [20, 40, 45]
    } else if has("glass") {
        [200, 220, 230]
    } else if has("ore") {
        [122, 122, 128]
    } else if has("stone")
        || has("slate")
        || has("cobble")
        || has("gravel")
        || has("tuff")
        || has("asphalt")
        || has("paving")
        || has("concrete")
        || has("cement")
        || has("tile")
        || has("brick")
        || has("road")
        || has("path")
        || has("metal")
        || has("steel")
        || has("iron")
        || has("copper")
        || has("slab")
    {
        [130, 130, 135]
    } else if has("wool") || has("carpet") || has("bed") {
        [190, 190, 195]
    } else {
        muted_color(name)
    }
}

/// 出现频率最高的地表方块，颜色对齐游戏内地图
fn exact_color(name: &str) -> Option<[u8; 3]> {
    Some(match name {
        "grass_block" => [145, 189, 89],
        "dirt" | "coarse_dirt" | "rooted_dirt" => [134, 96, 67],
        "farmland" => [110, 78, 52],
        "podzol" | "mycelium" => [140, 120, 135],
        "stone" | "andesite" | "smooth_stone" => [112, 112, 112],
        "cobblestone" | "stone_bricks" | "stone_brick_stairs" | "stone_brick_slab"
        | "mossy_cobblestone" | "cobbled_deepslate" => [122, 122, 118],
        "deepslate" | "tuff" => [78, 78, 84],
        "bedrock" => [85, 85, 85],
        "gravel" => [131, 127, 125],
        "clay" => [164, 168, 184],
        "sand" => [219, 211, 160],
        "red_sand" => [191, 106, 47],
        "sandstone" | "smooth_sandstone" | "cut_sandstone" => [216, 203, 155],
        "red_sandstone" => [186, 106, 50],
        "water" => [63, 118, 228],
        "lava" => [212, 90, 18],
        "ice" | "packed_ice" => [160, 200, 240],
        "blue_ice" => [116, 168, 231],
        "snow" | "snow_block" => [250, 250, 255],
        "oak_leaves" => [60, 130, 55],
        "spruce_leaves" => [45, 95, 45],
        "birch_leaves" => [128, 180, 92],
        "jungle_leaves" => [48, 118, 46],
        "acacia_leaves" => [110, 150, 60],
        "dark_oak_leaves" => [40, 100, 35],
        "mangrove_leaves" => [80, 140, 70],
        "cherry_leaves" => [226, 155, 190],
        "azalea_leaves" | "flowering_azalea_leaves" => [95, 150, 70],
        "short_grass" | "tall_grass" | "grass" | "fern" | "large_fern" => [145, 189, 89],
        "oak_log" | "spruce_log" | "birch_log" | "jungle_log" | "acacia_log" | "dark_oak_log"
        | "oak_planks" | "spruce_planks" | "birch_planks" | "jungle_planks" | "acacia_planks"
        | "dark_oak_planks" => [154, 125, 77],
        "moss_block" => [90, 140, 60],
        "netherrack" => [112, 2, 0],
        "soul_sand" | "soul_soil" => [85, 60, 48],
        "end_stone" => [219, 222, 158],
        "purpur_block" => [170, 118, 170],
        "obsidian" => [30, 28, 45],
        "crimson_nylium" | "warped_nylium" => [125, 45, 55],
        "basalt" | "smooth_basalt" | "blackstone" => [70, 68, 74],
        "magma_block" => [150, 70, 20],
        // 1.12 数字 ID 表里用到、老存档地表会碰到的几种
        "quartz_block" => [235, 230, 225],
        "prismarine" => [95, 160, 150],
        "glowstone" => [205, 180, 110],
        "nether_wart_block" => [115, 15, 15],
        "red_nether_bricks" => [80, 30, 35],
        "lily_pad" => [60, 130, 55],
        "dead_bush" => [140, 110, 50],
        "reeds" => [140, 180, 90],
        "furnace" => [110, 110, 110],
        "mushroom" => [150, 90, 80],
        _ => return None,
    })
}

/// 认不出来的方块（主要是模组方块）：给灰调，按名字散列定深浅。
/// 不用高饱和度色——那会把城市里的道路、建材染成刺眼的粉紫色块，
/// 跟地图观感完全不搭。这里只保证不同的方块深浅略有区别。
fn muted_color(name: &str) -> [u8; 3] {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    let l = 0.36 + (h % 7) as f32 * 0.025;
    hsl_to_rgb((h % 360) as f32, 0.10, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [
        ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json as j;

    fn nbt(v: serde_json::Value) -> Value {
        level::json_to_value(&v).unwrap()
    }

    /// 造一个只有地形的区块：Y=0 整层石头（单元素调色板），Y=1 整层空气
    fn flat_chunk() -> Value {
        nbt(j!({
            "xPos": 0,
            "zPos": 0,
            "Status": "minecraft:full",
            "sections": [
                { "Y": 0, "block_states": { "palette": [{ "Name": "minecraft:stone" }] } },
                { "Y": 1, "block_states": { "palette": [{ "Name": "minecraft:air" }] } },
            ],
        }))
    }

    #[test]
    fn surface_skips_air_sections() {
        let s = surface_ids(&flat_chunk()).expect("surface");
        assert_eq!(s.len(), 256);
        assert!(
            s.iter().all(|id| id == "minecraft:stone"),
            "整层石头，地表应全是石头"
        );
    }

    /// 打包数据（多元素调色板 + LongArray）要能正确解出下标
    #[test]
    fn packed_palette_decodes() {
        // 调色板 [air, stone]，4 bit 一项：x < 8 的格子放石头
        let mut longs = vec![0i64; 256];
        for y in 0..16usize {
            for z in 0..16usize {
                for x in 0..8usize {
                    let i = (y << 8) | (z << 4) | x;
                    longs[i / 16] |= 1i64 << ((i % 16) * 4);
                }
            }
        }
        let mut chunk = nbt(j!({
            "sections": [{
                "Y": 0,
                "block_states": { "palette": [
                    { "Name": "minecraft:air" },
                    { "Name": "minecraft:stone" },
                ] },
            }],
        }));
        if let Value::Compound(c) = &mut chunk {
            if let Some(Value::List(secs)) = c.get_mut("sections") {
                if let Some(Value::Compound(s)) = secs.first_mut() {
                    if let Some(Value::Compound(bs)) = s.get_mut("block_states") {
                        bs.insert("data".into(), Value::LongArray(fastnbt::LongArray::new(longs)));
                    }
                }
            }
        }

        let s = surface_ids(&chunk).expect("surface");
        assert_eq!(s[0], "minecraft:stone");
        assert_eq!(s[7], "minecraft:stone");
        assert_eq!(s[8], "");
        assert_eq!(s[15 * 16 + 15], "");
    }

    /// 一格压倒多数时取多数，少数方块不该翻盘
    #[test]
    fn cell_picks_majority() {
        let grass = intern_surface(&["minecraft:grass_block".into()])[0];
        let water = intern_surface(&["minecraft:water".into()])[0];
        let mut cell = Cell { ids: [0; SLOTS], votes: [0; SLOTS] };
        for _ in 0..30 {
            vote(&mut cell, grass);
        }
        for _ in 0..12 {
            vote(&mut cell, water);
        }
        assert_eq!(winning_id(&cell), grass);

        // 方块种类远多于槽位时，大宗方块也不能被挤掉
        let mut cell = Cell { ids: [0; SLOTS], votes: [0; SLOTS] };
        let ids: Vec<u16> = (0..40)
            .map(|i| intern_surface(&[format!("mod:block{i}")])[0])
            .collect();
        for _ in 0..20 {
            for id in &ids {
                vote(&mut cell, *id);
            }
        }
        vote(&mut cell, grass);
        vote(&mut cell, grass);
        assert_ne!(winning_id(&cell), 0);
    }

    /// 渲染：范围裁剪、降采样、未生成区块留空
    #[test]
    fn render_crops_and_downsamples() {
        let dir = std::env::temp_dir().join(format!("qookix-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        region::write_chunk(&dir, "overworld", 0, 0, &flat_chunk()).unwrap();

        let rect = Rect { x0: 0, z0: 0, x1: 32, z1: 32, step: 1 };
        let img = render(&dir, "overworld", rect, |_, _| {}).unwrap();
        assert_eq!((img.width, img.height), (32, 32));
        assert_eq!(img.rendered, 1);
        assert_ne!(img.data[0], UNKNOWN, "区块内的像素要有颜色");
        assert_eq!(img.data[(16 * 32) as usize], UNKNOWN, "区块外的像素留空");
        assert!(img.legend.iter().any(|(n, _, _)| n == "minecraft:stone"));

        let img2 = render(&dir, "overworld", Rect { step: 2, ..rect }, |_, _| {}).unwrap();
        assert_eq!((img2.width, img2.height), (16, 16));
        assert_eq!(img2.step, 2);

        let huge = Rect { x0: 0, z0: 0, x1: 4096, z1: 4096, step: 1 };
        assert!(render(&dir, "overworld", huge, |_, _| {}).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同一区域渲染两次结果必须一致（第二次全走缓存，不能画出不一样的东西）
    #[test]
    fn repeat_render_is_identical() {
        let dir = std::env::temp_dir().join(format!("qookix-map-repeat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        region::write_chunk(&dir, "overworld", 0, 0, &flat_chunk()).unwrap();

        let rect = Rect { x0: 0, z0: 0, x1: 32, z1: 32, step: 1 };
        let a = render(&dir, "overworld", rect, |_, _| {}).unwrap();
        let b = render(&dir, "overworld", rect, |_, _| {}).unwrap();
        assert_eq!(a.data, b.data, "缓存命中的结果要和首次一致");
        assert_eq!(a.palette, b.palette);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_region_replaced_at_the_same_path_is_decoded_again() {
        let world = tempfile::tempdir().unwrap();
        let root = world.path();
        let rect = Rect { x0: 0, z0: 0, x1: 16, z1: 16, step: 1 };
        region::write_chunk(root, "overworld", 0, 0, &flat_chunk()).unwrap();
        let first = render(root, "overworld", rect, |_, _| {}).unwrap();
        assert!(first.legend.iter().any(|(name, _, _)| name == "minecraft:stone"));

        let changed = nbt(j!({ "sections": [
            { "Y": 0, "block_states": { "palette": [{ "Name": "minecraft:gold_block" }] } }
        ] }));
        region::write_chunk(root, "overworld", 0, 0, &changed).unwrap();
        let second = render(root, "overworld", rect, |_, _| {}).unwrap();
        assert!(second.legend.iter().any(|(name, _, _)| name == "minecraft:gold_block"));
        assert!(!second.legend.iter().any(|(name, _, _)| name == "minecraft:stone"));
    }

    #[cfg(unix)]
    #[test]
    fn cache_keys_preserve_case_sensitive_worlds() {
        let world = tempfile::tempdir().unwrap();
        let lower = world.path().join("world");
        let upper = world.path().join("World");
        std::fs::create_dir(&lower).unwrap();
        if std::fs::create_dir(&upper).is_ok() {
            assert_ne!(world_key(&lower), world_key(&upper));
        }
    }

    /// 1.13~1.17 的区块把 section 塞在 Level 里，键名还是大写的 Sections，
    /// 而且 Palette / BlockStates 直接挂在 section 上（没有 block_states 这层壳）。
    /// 这条路径挂了的话老存档整张地图会是空白。
    fn old_section(names: &[&str], longs: Vec<i64>) -> Value {
        let palette: Vec<Value> = names
            .iter()
            .map(|n| nbt(j!({ "Name": n })))
            .collect();
        let mut m = std::collections::HashMap::new();
        m.insert("Y".to_string(), Value::Byte(0));
        m.insert("Palette".to_string(), Value::List(palette));
        m.insert(
            "BlockStates".to_string(),
            Value::LongArray(fastnbt::LongArray::new(longs)),
        );
        Value::Compound(m)
    }

    fn old_chunk(sections: Vec<Value>) -> Value {
        let mut level = std::collections::HashMap::new();
        level.insert("Sections".to_string(), Value::List(sections));
        let mut root = std::collections::HashMap::new();
        root.insert("Level".to_string(), Value::Compound(level));
        root.insert("DataVersion".to_string(), Value::Int(2578));
        Value::Compound(root)
    }

    /// 按给定位宽打包（val 全相同时很好构造）
    fn pack(vals: &[u64], bits: usize, cross: bool) -> Vec<i64> {
        let per = 64 / bits;
        let n = if cross {
            (vals.len() * bits).div_ceil(64)
        } else {
            vals.len().div_ceil(per)
        };
        let mut buf = vec![0u64; n + 1];
        for (i, v) in vals.iter().enumerate() {
            if cross {
                let bit = i * bits;
                let (li, off) = (bit / 64, bit % 64);
                buf[li] |= v << off;
                if off + bits > 64 {
                    buf[li + 1] |= v >> (64 - off);
                }
            } else {
                buf[i / per] |= v << ((i % per) * bits);
            }
        }
        buf[..n].iter().map(|x| *x as i64).collect()
    }

    #[test]
    fn reads_old_world_sections() {
        // 17 个调色板项 → 位宽 5，两种打包方式的 long 数量不同（342 / 320）
        let mut names = vec!["minecraft:air"];
        for _ in 0..16 {
            names.push("minecraft:stone");
        }
        let vals = vec![1u64; 4096];

        for cross in [false, true] {
            let chunk = old_chunk(vec![old_section(&names, pack(&vals, 5, cross))]);
            let s = surface_ids(&chunk).expect("老格式也要能解出地表");
            assert!(
                s.iter().all(|id| id == "minecraft:stone"),
                "整层石头，地表应全是石头（cross={cross}）"
            );
        }
    }

    /// 1.12 及更早：Sections 里没有调色板，只有 4096 个数字 ID 的 Blocks。
    /// 认不出这条路径的话，1.12 存档的地图会整片空白。
    #[test]
    fn reads_legacy_number_blocks() {
        let mut blocks = vec![0i8; 4096];
        for z in 0..16 {
            for x in 0..16 {
                // 顶层整层草方块（ID 2），其余留空
                blocks[(15 << 8) | (z << 4) | x] = 2;
            }
        }
        let mut m = std::collections::HashMap::new();
        m.insert("Y".to_string(), Value::Byte(0));
        m.insert(
            "Blocks".to_string(),
            Value::ByteArray(fastnbt::ByteArray::new(blocks)),
        );
        let chunk = old_chunk(vec![Value::Compound(m)]);

        let s = surface_ids(&chunk).expect("1.12 的 Blocks 也要能解出地表");
        assert!(
            s.iter().all(|id| id == "grass_block"),
            "顶层是草方块，地表应全是草"
        );
        // 数字 ID 要能落到配色表里，而不是一律灰
        assert_eq!(block_color("grass_block"), [145, 189, 89]);
        assert_eq!(block_color("water"), [63, 118, 228]);
    }

    #[test]
    fn color_lookup_is_stable() {
        assert_eq!(block_color("minecraft:grass_block"), [145, 189, 89]);
        assert_eq!(block_color("minecraft:water"), [63, 118, 228]);
        // 认不出的方块：同名同色，且是低饱和的灰调（不刺眼）
        assert_eq!(block_color("mod:weird_block"), block_color("mod:weird_block"));
        let c = block_color("mod:weird_block");
        let max = c.iter().max().unwrap();
        let min = c.iter().min().unwrap();
        assert!(max - min < 60, "模组方块颜色应该偏灰: {c:?}");
        assert_eq!(bits_for(2), 4);
        assert_eq!(bits_for(17), 5);
    }
}
