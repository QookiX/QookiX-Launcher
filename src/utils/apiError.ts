import i18n from "../i18n";

/**
 * 后端稳定错误码桥接：后端把命令错误写成 `[qx:<code>] <中文回退>`，
 * 这里识别前缀并用 i18n 翻译；未知 code / 旧纯文本错误回退显示原文。
 * 与 qookix 的结构化 ApiError 并存，互不干扰。
 */
const TAGGED = /^\[qx:([^\]]+)\]\s*([\s\S]*)$/;

export function parseApiError(err: unknown): { code: string | null; fallback: string } {
  const raw = String(err instanceof Error ? err.message : err);
  const m = TAGGED.exec(raw);
  return m ? { code: m[1] ?? null, fallback: m[2] ?? "" } : { code: null, fallback: raw };
}

/** 取稳定错误码；非带码错误返回 null。用于以 code 做逻辑判断，替代中文子串匹配。 */
export function apiErrorCode(err: unknown): string | null {
  return parseApiError(err).code;
}

/** 取用户可读文案：已知 code 走 i18n，其余显示后端回退文本。 */
export function apiErrorMessage(err: unknown): string {
  const { code, fallback } = parseApiError(err);
  if (code) {
    const key = `apiErr.${code}`;
    if (i18n.global.te(key)) return i18n.global.t(key);
  }
  return fallback;
}
