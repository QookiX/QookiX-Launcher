use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

/// 注意：这只是 Base64 **编码**，不是加密！仅用于避免 token 以明文形式
/// 一眼可见地躺在 accounts.json 里，任何能读到该文件的人都可以直接解码还原。
/// 若需要真正的安全存储，应改用 OS 级凭据管理（Windows DPAPI / keychain）。
fn obfuscate_token<S>(token: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&STANDARD.encode(token.as_bytes()))
}

/// `obfuscate_token` 的逆操作；解码失败时原样返回，向后兼容历史明文数据。
fn deobfuscate_token<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s: String = Deserialize::deserialize(deserializer)?;
    match STANDARD.decode(&s) {
        Ok(bytes) => Ok(String::from_utf8(bytes).unwrap_or(s)),
        Err(_) => Ok(s),
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    /// Absolute path to the launcher data root (instances, libraries, assets...)
    pub data_dir: String,
    /// User-selected Java executable (absolute path). None = auto detect
    pub java_path: Option<String>,
    pub max_memory_mb: u32,
    pub min_memory_mb: u32,
    /// Memory mode: "auto" | "custom" (default "custom")
    pub memory_mode: String,
    /// Extra JVM arguments (one per line or space separated)
    pub jvm_args: String,
    /// Extra game arguments
    pub game_args: String,
    /// Parallel download tasks (how many files to download concurrently)
    pub download_threads: usize,
    /// Threads per file for chunked (ranged) download
    pub download_chunk_threads: usize,
    /// CurseForge API key (optional; required for CurseForge features).
    /// 敏感：下发给前端前必须过 `settings::frontend_view`，不能直接返回 `Settings`。
    pub curseforge_api_key: Option<String>,
    /// "dark" | "light"
    pub theme: String,
    /// 主题强调色（hex，如 "#e89a4b"）
    pub theme_color: String,
    /// 界面语言："zh-CN" | "en-US"
    pub language: String,
    /// What happens when the window is closed: "ask"（每次询问，默认）| "minimize" | "quit"
    pub close_behavior: String,
    /// 用户是否已明确选择过关闭行为（设置页点选或弹窗勾选「保持我的选择」）。
    /// 为 false 且值为旧版默认值 "minimize" 时，会在加载时迁移为新默认「每次询问」。
    pub close_behavior_prompted: bool,
    /// Auto launch last played instance on startup
    pub auto_launch: bool,
    /// Keep the launcher window on top of the game while it runs
    pub keep_open: bool,
    /// Microsoft OAuth application (client) id used for sign-in
    pub ms_client_id: String,
    /// 拾木空间（mcimg）OAuth 应用 ID。空则回退到 SHIMU_CLIENT_ID 编译期常量。
    /// 非敏感（OAuth 授权页地址里本就会带上），可以下发给前端。
    #[serde(default)]
    pub shimu_client_id: String,
    /// 拾木空间 OAuth 应用密钥，**仅用于后端换 token**。
    /// 敏感：下发给前端前必须过 `settings::frontend_view`。
    #[serde(default)]
    pub shimu_client_secret: Option<String>,
    /// LittleSkin OAuth2 应用 ID（用于「通过 OAuth 访问 Yggdrasil API」）。
    /// 用于开发构建中的个人测试客户端，可下发前端。
    #[serde(default)]
    pub littleskin_client_id: String,
    /// LittleSkin OAuth2 应用密钥，**仅用于后端换 token**。
    /// 敏感：下发给前端前必须过 `settings::frontend_view`。
    #[serde(default)]
    pub littleskin_client_secret: Option<String>,
    /// Currently selected account (uuid) used when an instance has no override
    pub selected_account: Option<String>,
    /// 下载代理模式："system"（系统代理，默认）| "direct"（直连）| "custom"（自定义）
    pub proxy_mode: String,
    /// HTTP/SOCKS proxy URL for downloads（`proxy_mode == "custom"` 时生效，如 "http://127.0.0.1:7890"）
    pub proxy: Option<String>,
    /// 下载镜像源 id："official" | "bmclapi" | "custom"
    pub mirror: String,
    /// 自定义镜像根地址（`mirror == "custom"` 时生效），需兼容 BMCLAPI 接口
    pub mirror_custom: String,
    /// 内容 API 镜像 id："official"（默认，官方源） | "mcim" | "custom"。
    /// 只影响发现页 / 内容详情的 Modrinth、CurseForge 查询接口，与下载镜像相互独立。
    pub content_mirror: String,
    /// 自定义内容 API 镜像根地址（`content_mirror == "custom"` 时生效），
    /// 根地址下需提供 `/modrinth/v2` 与 `/curseforge/v1`；也可直接填平台专属地址
    pub content_mirror_custom: String,
    /// 背景类型："gradient"（渐变底色） | "image"（自定义图片） | "scene"（实时渲染的动态场景）。
    /// 空字符串 = 自动：有 background_image 用图片，否则用渐变（兼容 0.21 及更早版本的配置）。
    pub background_mode: String,
    /// 动态场景 id（background_mode 为 "scene" 时生效），取值见前端 scenes.ts。
    /// 空字符串 = 默认场景（海岛），保证老配置升级后外观不变。
    pub background_scene: String,
    /// 动态场景画质："low"（流畅 / 省电） | "medium"（均衡） | "high"（高清）。
    /// 空字符串 = 默认档（medium），兼容没有这个字段的旧配置。
    pub background_quality: String,
    /// 自定义背景图片绝对路径（background_mode 为 "image" 时生效）
    pub background_image: Option<String>,
    /// 背景图片模糊半径 px（0-50）
    pub background_blur: u32,
    /// 背景暗化程度 0-100（图片与动态场景共用，数值越大前景内容越清晰）
    pub background_dim: u32,
    /// 磨砂卡片模糊半径 px（0-30）
    pub glass_blur: u32,
    /// 新闻页面与侧边栏新闻入口是否显示
    pub show_news: bool,
    /// 用户在设置页选择隐藏的侧边栏导航项 name 列表
    #[serde(default)]
    pub hidden_nav_items: Vec<String>,
    /// 用户点击「忽略此版本」后记录的版本号。启动时若为同一版本则不再弹窗提示，
    /// 出现更新的版本时恢复提醒。
    pub dismissed_update_version: Option<String>,
    /// 启动时自动检查并下载更新（检测到新版本直接下载安装，无需手动确认）
    pub auto_update: bool,
    /// 应用自更新源："bucket"（对象存储，默认） | "github"（GitHub Releases 官方源）
    pub update_source: String,
    /// 内容描述翻译服务："default"（自建翻译服务） | "custom"（OpenAI 兼容接口）
    pub translate_provider: String,
    /// 自定义翻译 API 的 OpenAI 兼容 base（如 https://api.deepseek.com/v1）
    pub translate_api_base: String,
    /// 自定义翻译 API 的密钥。
    /// 敏感：下发给前端前必须过 `settings::frontend_view`。
    #[serde(default)]
    pub translate_api_key: Option<String>,
    /// 自定义翻译使用的模型名（如 deepseek-chat）。
    /// 定制整合包的「本机生成」复用这套配置，不再单独存一份。
    pub translate_api_model: String,
    /// 定制整合包自动包含的基础模组档位：
    /// 0=不加；1=配方查看+性能优化；2=再加实用工具；3=再加扩展。
    /// 由服务端按当前 mc/loader 选版本加入，避免客户端重复装、版本冲突。
    #[serde(default)]
    pub wish_base_tier: i32,
    /// 新手向导是否已完成（首次启动为 false，完成后置 true）
    pub onboarding_completed: bool,
    /// 打开内容详情时自动加载正文译文（默认关，手动点「翻译」不受此限）
    pub body_translate_auto: bool,
    /// 是否向好友显示「我正在玩什么」（实例名 / 版本 / 加载器）。
    /// 只影响 QookiX 账号的心跳上报，默认开；老配置缺这个键时按 true 处理。
    #[serde(default = "default_true")]
    pub share_activity: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_dir: String::new(),
            java_path: None,
            max_memory_mb: 4096,
            min_memory_mb: 512,
            memory_mode: "auto".into(),
            jvm_args: String::new(),
            game_args: String::new(),
            download_threads: 8,
            download_chunk_threads: 4,
            curseforge_api_key: None,
            theme: "dark".into(),
            theme_color: "#e89a4b".into(),
            language: "zh-CN".into(),
            close_behavior: "ask".into(),
            close_behavior_prompted: false,
            auto_launch: false,
            keep_open: true,
            ms_client_id: "00000000-0000-0000-0000-000000000000".into(),
            shimu_client_id: String::new(),
            shimu_client_secret: None,
            littleskin_client_id: String::new(),
            littleskin_client_secret: None,
            selected_account: None,
            proxy_mode: "system".into(),
            proxy: None,
            // 默认 BMCLAPI：国内直连 Mojang 官方源经常超时，镜像失败时
            // 下载器仍会自动回退官方（海外用户手动切回官方即可）
            mirror: "bmclapi".into(),
            mirror_custom: String::new(),
            // 内容 API 默认官方源：镜像属于第三方服务，首次使用应由用户主动选择
            content_mirror: "official".into(),
            content_mirror_custom: String::new(),
            background_mode: String::new(),
            background_scene: String::new(),
            background_quality: String::new(),
            background_image: None,
            background_blur: 0,
            background_dim: 45,
            glass_blur: 8,
            show_news: true,
            hidden_nav_items: Vec::new(),
            dismissed_update_version: None,
            auto_update: false,
            update_source: "bucket".into(),
            translate_provider: "default".into(),
            translate_api_base: String::new(),
            translate_api_key: None,
            translate_api_model: String::new(),
            wish_base_tier: 1,
            onboarding_completed: false,
            body_translate_auto: false,
            share_activity: true,
        }
    }
}

// ---------------------------------------------------------------------------
// Loader / Instance
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum LoaderType {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

impl LoaderType {
    pub fn as_str(&self) -> &'static str {
        match self {
            LoaderType::Vanilla => "vanilla",
            LoaderType::Fabric => "fabric",
            LoaderType::Quilt => "quilt",
            LoaderType::Forge => "forge",
            LoaderType::NeoForge => "neoforge",
        }
    }
}

/// 前端传来的加载器字符串 → LoaderType 的统一解析入口，
/// 替代散落在各命令里的重复 match 块。
impl std::str::FromStr for LoaderType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "vanilla" => Ok(LoaderType::Vanilla),
            "fabric" => Ok(LoaderType::Fabric),
            "quilt" => Ok(LoaderType::Quilt),
            "forge" => Ok(LoaderType::Forge),
            "neoforge" => Ok(LoaderType::NeoForge),
            _ => Err("未知加载器".into()),
        }
    }
}

/// A single installed content item (mod / resource pack / shader) tracked
/// so it can be upgraded later.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct InstalledContent {
    pub filename: String,
    /// modrinth | curseforge | manual
    pub source: String,
    /// Modrinth project id or CurseForge mod id
    pub project_id: Option<String>,
    /// Modrinth/CurseForge project slug (用于 WikiEntries 中文名映射)
    #[serde(default)]
    pub slug: Option<String>,
    /// Modrinth version id or CurseForge file id
    pub version_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    /// Mod 内部 id（fabric 的 "sodium" / forge 的 modId），用于中文名映射与精确识别
    #[serde(default)]
    pub mod_id: Option<String>,
    /// 作者列表（从 fabric.mod.json / mods.toml 提取）
    #[serde(default)]
    pub authors: Option<Vec<String>>,
    /// Mod 描述（可选，从 jar 内元数据提取）
    #[serde(default)]
    pub description: Option<String>,
    pub installed_at: u64,
    pub size: u64,
    /// Project icon URL (shown in content lists)
    #[serde(default)]
    pub icon: Option<String>,
    /// Whether the content is enabled (mods can be disabled per-instance)
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool { true }

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: LoaderType,
    pub loader_version: Option<String>,
    pub created: u64,
    pub last_played: Option<u64>,
    /// 累计游玩时长（秒）。游戏进程退出时由 launch 钩子累加；
    /// serde(default) 保证旧版本 qookix.json 缺字段时兼容。
    #[serde(default)]
    pub total_play_time: u64,
    /// Game files are fully installed and ready to launch
    pub installed: bool,
    pub icon: Option<String>,
    /// 实例别名：用于 qookix://launch/<alias> 协议启动（唯一、小写、无空格）
    #[serde(default)]
    pub alias: Option<String>,
    // per-instance overrides (fall back to settings)
    pub max_memory_mb: Option<u32>,
    /// Memory allocation mode: "global" | "auto" | "custom" (defaults to global)
    #[serde(default)]
    pub memory_mode: Option<String>,
    pub jvm_args: Option<String>,
    pub game_args: Option<String>,
    pub java_path: Option<String>,
    pub account_id: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub mods: Vec<InstalledContent>,
    pub resource_packs: Vec<InstalledContent>,
    pub shaders: Vec<InstalledContent>,
    /// 实例是否通过符号链接方式从外部 .minecraft 导入
    #[serde(default)]
    pub is_symlink: bool,
    /// 导入来源的 .minecraft 路径（符号链接模式下用于提醒与溯源）
    #[serde(default)]
    pub source_path: Option<String>,
    /// 所属分组 id（None 表示未分组）
    #[serde(default)]
    pub group: Option<String>,
    /// 游戏正常退出后是否自动为本次游玩过的本地存档创建备份
    #[serde(default)]
    pub auto_backup_on_exit: bool,
}

impl Default for Instance {
    /// 中性占位实例：id/name 为空、未安装、无任何覆盖配置。
    ///
    /// 用于下载进度事件里的占位实例（Java 运行时、整合包安装）等场景。
    /// 有了它，结构体新增字段时只需改这里，而不用同步改散落各处的
    /// 手写构造（否则每加一个字段就要 4~5 处连改，极易漏）。
    /// 真实创建实例时在 `..Default::default()` 之上覆盖有意义的字段即可。
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            mc_version: String::new(),
            loader: LoaderType::Vanilla,
            loader_version: None,
            created: 0,
            last_played: None,
            total_play_time: 0,
            installed: false,
            icon: None,
            alias: None,
            max_memory_mb: None,
            memory_mode: None,
            jvm_args: None,
            game_args: None,
            java_path: None,
            account_id: None,
            resolution: None,
            mods: Vec::new(),
            resource_packs: Vec::new(),
            shaders: Vec::new(),
            is_symlink: false,
            source_path: None,
            group: None,
            auto_backup_on_exit: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Instance groups
// ---------------------------------------------------------------------------

/// 实例分组，单独持久化在 `instance_groups.json`。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct InstanceGroup {
    pub id: String,
    pub name: String,
    /// 主题色（任意 CSS 颜色）；为空时前端回退到默认强调色
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub created: u64,
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Account {
    Offline {
        uuid: String,
        username: String,
        created: u64,
    },
    Microsoft {
        uuid: String,
        username: String,
        created: u64,
        #[serde(serialize_with = "obfuscate_token", deserialize_with = "deobfuscate_token")]
        msa_refresh_token: String,
        #[serde(serialize_with = "obfuscate_token", deserialize_with = "deobfuscate_token")]
        msa_access_token: String,
        msa_expires_at: u64,
    },
    /// authlib-injector 皮肤站账号（LittleSkin / 任意自建站）。
    Yggdrasil {
        uuid: String,
        username: String,
        created: u64,
        /// 皮肤站角色的 accessToken（登录/刷新获得，启动时作为 auth_access_token）
        #[serde(serialize_with = "obfuscate_token", deserialize_with = "deobfuscate_token")]
        access_token: String,
        /// 登录时生成并保持一致的 clientToken（Yggdrasil 协议要求）
        client_token: String,
        /// 皮肤站 Yggdrasil API root（如 https://littleskin.cn/api/yggdrasil）
        server: String,
        /// 展示名（如 LittleSkin / 自建站）
        server_name: String,
    },
}

impl Account {
    pub fn uuid(&self) -> &str {
        match self {
            Account::Offline { uuid, .. } => uuid,
            Account::Microsoft { uuid, .. } => uuid,
            Account::Yggdrasil { uuid, .. } => uuid,
        }
    }
    pub fn username(&self) -> &str {
        match self {
            Account::Offline { username, .. } => username,
            Account::Microsoft { username, .. } => username,
            Account::Yggdrasil { username, .. } => username,
        }
    }
    pub fn is_microsoft(&self) -> bool {
        matches!(self, Account::Microsoft { .. })
    }
    /// Yggdrasil 账号的皮肤站 API root；其它账号类型为 None。
    pub fn yggdrasil_server(&self) -> Option<&str> {
        match self {
            Account::Yggdrasil { server, .. } => Some(server),
            _ => None,
        }
    }
    /// 下发 WebView 的统一账号投影：任何令牌字段都不离开后端。
    pub fn public_value(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(obj) = v.as_object_mut() {
            for key in [
                "msa_refresh_token",
                "msa_access_token",
                "access_token",
                "client_token",
            ] {
                obj.remove(key);
            }
        }
        v
    }
}

// ---------------------------------------------------------------------------
// Mojang metadata
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<ManifestVersion>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Latest {
    pub release: String,
    pub snapshot: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ManifestVersion {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    pub time: String,
    #[serde(rename = "releaseTime")]
    pub release_time: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct VersionJson {
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(rename = "mainClass", default)]
    pub main_class: Option<String>,
    #[serde(rename = "minecraftArguments", default)]
    pub minecraft_arguments: Option<String>,
    #[serde(default)]
    pub arguments: Option<Arguments>,
    #[serde(rename = "assetIndex", default)]
    pub asset_index: Option<AssetIndex>,
    #[serde(default)]
    pub downloads: VersionDownloads,
    #[serde(default)]
    pub libraries: Vec<Library>,
    #[serde(default)]
    pub logging: Option<Logging>,
    #[serde(rename = "inheritsFrom", default)]
    pub inherits_from: Option<String>,
    #[serde(default)]
    pub java_version: Option<JavaVersion>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct VersionDownloads {
    pub client: Option<DownloadFile>,
    pub server: Option<DownloadFile>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DownloadFile {
    pub sha1: String,
    pub size: u64,
    pub url: String,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AssetIndex {
    pub id: String,
    pub sha1: String,
    pub size: u64,
    #[serde(rename = "totalSize", default)]
    pub total_size: u64,
    pub url: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AssetIndexFile {
    #[serde(default)]
    pub objects: HashMap<String, AssetObject>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AssetObject {
    pub hash: String,
    pub size: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Library {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    #[serde(default)]
    pub rules: Option<Vec<Rule>>,
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
    #[serde(default)]
    pub extract: Option<Extract>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LibraryDownloads {
    pub artifact: Option<DownloadFile>,
    #[serde(default)]
    pub classifiers: Option<HashMap<String, DownloadFile>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Extract {
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Rule {
    pub action: String,
    #[serde(default)]
    pub os: Option<OsRule>,
    #[serde(default)]
    pub features: Option<HashMap<String, bool>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct OsRule {
    pub name: Option<String>,
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Arguments {
    #[serde(default)]
    pub game: Option<Vec<ArgumentValue>>,
    #[serde(default)]
    pub jvm: Option<Vec<ArgumentValue>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(untagged)]
pub enum ArgumentValue {
    Str(String),
    Rule(ArgumentRule),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ArgumentRule {
    #[serde(default)]
    pub rules: Vec<Rule>,
    pub value: ArgumentValueInner,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(untagged)]
pub enum ArgumentValueInner {
    Str(String),
    List(Vec<String>),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Logging {
    #[serde(default)]
    pub client: Option<LoggingClient>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LoggingClient {
    pub argument: String,
    pub file: DownloadFile,
    #[serde(rename = "type", default)]
    pub kind: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct JavaVersion {
    #[serde(rename = "majorVersion")]
    pub major_version: u32,
}

/// Pending Microsoft device-code login flow.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MsFlow {
    pub device_code: String,
    pub interval: u64,
    pub expires_at: u64,
    pub client_id: String,
}

// ---------------------------------------------------------------------------
// Loader metadata (Fabric / Quilt)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LoaderMetaEntry {
    pub loader: LoaderMeta,
    pub intermediary: IntermediaryMeta,
    #[serde(rename = "launcherMeta")]
    pub launcher_meta: LauncherMeta,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LoaderMeta {
    pub version: String,
    #[serde(default)]
    pub stable: bool,
    #[serde(default)]
    pub maven: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct IntermediaryMeta {
    pub version: String,
    #[serde(default)]
    pub maven: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LauncherMeta {
    #[serde(rename = "mainClass", default, deserialize_with = "de_main_class")]
    pub main_class: Option<String>,
    #[serde(default)]
    pub libraries: Option<HashMap<String, Vec<MetaLibrary>>>,
}

/// Fabric/Quilt meta: `mainClass` is either a plain string (older metas) or
/// an object `{ "client": ..., "server": ... }` (newer metas).
fn de_main_class<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::String(s) => Ok(Some(s)),
        serde_json::Value::Object(m) => Ok(m
            .get("client")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string())),
        _ => Ok(None),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MetaLibrary {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

// ---------------------------------------------------------------------------
// Frontend-facing DTOs
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct JavaInfo {
    pub path: String,
    pub version: String,
    pub major: u32,
    pub vendor: String,
    pub arch: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct JavaDetection {
    pub candidates: Vec<JavaInfo>,
    pub selected: Option<JavaInfo>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct InstallPlan {
    pub instance_id: String,
    pub total_bytes: u64,
    pub file_count: usize,
    /// `true` when the user asked for symlinks but the OS denied the privilege,
    /// so the migration silently fell back to a normal copy.
    pub symlink_fallback: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LaunchResult {
    pub pid: u32,
    pub task_id: u64,
}

/// Maven coordinate -> local path under `libraries/`
pub fn maven_to_path(name: &str) -> Option<PathBuf> {
    // group:artifact:version[:classifier]
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let (group, artifact, version) = (parts[0], parts[1], parts[2]);
    let classifier = if parts.len() > 3 { parts[3] } else { "" };
    // 路径穿越防护：逐段拒绝空 / "." / ".." / 含路径分隔符的片段。maven 坐标来自
    // version JSON（可经恶意整合包或自定义镜像注入），不校验则能拼出逃出 libraries_dir
    // 的路径（如 group=.. 或 version=1.0/../../evil），进而任意写库目录外文件。
    let bad = |s: &str| {
        s.is_empty() || s == "." || s == ".." || s.contains('/') || s.contains('\\')
    };
    if group.split('.').any(bad)
        || bad(artifact)
        || bad(version)
        || (!classifier.is_empty() && bad(classifier))
    {
        return None;
    }
    let mut p = PathBuf::new();
    for seg in group.split('.') {
        p.push(seg);
    }
    p.push(artifact);
    p.push(version);
    let file = if classifier.is_empty() {
        format!("{artifact}-{version}.jar")
    } else {
        format!("{artifact}-{version}-{classifier}.jar")
    };
    p.push(file);
    Some(p)
}

// ---------------------------------------------------------------------------
// Hosted game servers
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ServerCore {
    Vanilla,
    Paper,
    Spigot,
    Purpur,
    Forge,
    Fabric,
}

impl ServerCore {
    pub fn as_str(&self) -> &'static str {
        match self {
            ServerCore::Vanilla => "vanilla",
            ServerCore::Paper => "paper",
            ServerCore::Spigot => "spigot",
            ServerCore::Purpur => "purpur",
            ServerCore::Forge => "forge",
            ServerCore::Fabric => "fabric",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ServerConfig {
    pub id: String,
    pub name: String,
    pub core: ServerCore,
    pub mc_version: String,
    #[serde(default = "default_server_port")]
    pub port: u16,
    #[serde(default = "default_server_max_mem")]
    pub max_memory_mb: u32,
    #[serde(default = "default_server_min_mem")]
    pub min_memory_mb: u32,
    #[serde(default = "default_server_motd")]
    pub motd: String,
    #[serde(default)]
    pub eula: bool,
    pub created: u64,
    #[serde(default)]
    pub last_started: Option<u64>,
    #[serde(default)]
    pub java_path: Option<String>,
    #[serde(default)]
    pub jvm_args: Option<String>,
    #[serde(default)]
    pub stop_command: Option<String>,
}

fn default_server_port() -> u16 {
    25565
}
fn default_server_max_mem() -> u32 {
    2048
}
fn default_server_min_mem() -> u32 {
    1024
}
fn default_server_motd() -> String {
    "A Minecraft Server".into()
}

// ---------------------------------------------------------------------------
// Pinned items (首页快捷卡片 / 侧边栏图标)
// ---------------------------------------------------------------------------

/// 固定项：可固定到「首页」(home) 或「侧边栏」(sidebar)，两者各自独立。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct PinItem {
    /// 唯一标识：`instanceId:type:key:target`
    pub id: String,
    /// "server" | "world" | "instance"
    #[serde(rename = "type", default)]
    pub pin_type: String,
    /// 固定位置："home" | "sidebar"
    pub target: String,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
    #[serde(default)]
    pub instance_icon: Option<String>,
    #[serde(default)]
    pub mc_version: String,
    #[serde(default)]
    pub loader: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub world: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
}
