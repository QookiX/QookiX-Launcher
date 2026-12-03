//! 稳定错误码：后端错误文本统一带 `[qx:<code>] <中文回退>` 前缀。
//!
//! IPC 里错误仍以普通 String 传递（不改命令签名），前端 `utils/apiError.ts`
//! 识别前缀后用 i18n 翻译，未知 code 或旧版纯文本错误回退显示后半段。
//! 这样既让文案随语言切换，又保持对旧前端/第三方调用的兼容性。

/// 生成带稳定 code 的错误文本。
pub fn tagged(code: &str, fallback: impl std::fmt::Display) -> String {
    format!("[qx:{code}] {fallback}")
}

/// 常用错误码。前端 `i18n` 的 `apiErr.*` 与之对应。
pub mod code {
    pub const HOME_READ: &str = "home.readFailed";
    pub const HOME_SAVE: &str = "home.saveFailed";
    pub const HOME_RESET: &str = "home.resetFailed";
    pub const MS_CLIENT_ID: &str = "account.msClientIdMissing";
    pub const OFFLINE_NAME_EMPTY: &str = "account.offlineNameEmpty";
    pub const OFFLINE_NAME_LONG: &str = "account.offlineNameTooLong";
    pub const OFFLINE_UUID_INVALID: &str = "account.offlineUuidInvalid";
    pub const YGG_URL_EMPTY: &str = "ygg.apiUrlEmpty";
    pub const YGG_CREDENTIALS: &str = "ygg.credentialsRequired";
    pub const YGG_NO_CHARACTER: &str = "ygg.noCharacter";
    pub const YGG_REFRESH: &str = "ygg.refreshFailed";
    /// 皮肤站 401/403：令牌失效，需重新登录（A89 前端据此弹账号抽屉）
    pub const YGG_SESSION_EXPIRED: &str = "ygg.sessionExpired";
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tagged_is_parseable() {
        let s = tagged(code::YGG_SESSION_EXPIRED, "请重新登录");
        assert_eq!(s, "[qx:ygg.sessionExpired] 请重新登录");
        let rest = s.strip_prefix("[qx:").unwrap().split_once("] ").unwrap();
        assert_eq!(rest.0, "ygg.sessionExpired");
        assert_eq!(rest.1, "请重新登录");
    }
}
