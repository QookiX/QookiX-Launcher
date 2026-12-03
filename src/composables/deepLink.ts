/**
 * qookix:// 协议唤起处理。
 *
 * 支持的 URL：
 *   qookix://skin              → 打开皮肤中心
 *   qookix://instances         → 打开实例列表
 *   qookix://news              → 打开发现页（新闻已并入）
 *   qookix://settings          → 打开设置
 *   qookix://launch/<别名>      → 启动设置了该别名的实例
 *   qookix://oauth/callback     → 拾木空间 OAuth 回调（?code=..&state=..）
 *   qookix://oauth/littleskin/callback → LittleSkin OAuth2 回调（?code=..&state=..）
 *
 * 两条到达路径（都会进入 onOpenUrl）：
 *   - 冷启动：deep-link 插件在 Rust 侧解析 argv 后发出 deep-link://new-url
 *   - 运行中唤起：tauri-plugin-single-instance 把二次启动的 argv 转发回
 *     主实例（lib.rs 回调里过滤 qookix:// 并重发同一事件），主实例 JS 端收到
 */
import { onOpenUrl } from "@tauri-apps/plugin-deep-link";
import type { createTauriListenerScope } from "./tauriListeners";
import { api } from "../api";
import { useAccountsStore } from "../stores/accounts";
import { useInstancesStore } from "../stores/instances";
import { shimuErrorMessage, useShimuStore } from "../stores/shimu";
import { notifySuccess, notifyError, notifyWarning } from "./notify";
import { openDownloadsDrawer } from "./useDownloadsDrawer";
import router from "../router";
import i18n from "../i18n";
import { log as devLog, warn as devWarn, error as devError } from "../utils/logger";

/** 页面级 scheme → 路由路径映射 */
const PAGE_ROUTES: Record<string, string> = {
  home: "/",
  browse: "/browse",
  instances: "/instances",
  multiplayer: "/multiplayer",
  skins: "/skins",
  skin: "/skins", // 单数别名
  settings: "/settings",
  news: "/browse",
};

function parseLauncherUrl(raw: string) {
  try {
    const url = new URL(raw);
    if (url.protocol !== "qookix:" || url.username || url.password) return null;
    const host = url.hostname.toLowerCase();
    const path = decodeURIComponent(url.pathname.replace(/^\/+|\/+$/g, ""));
    return { url, host, path };
  } catch {
    return null;
  }
}

async function handleUrl(raw: string) {
  const request = parseLauncherUrl(raw);
  if (!request) {
    devWarn("[deeplink] invalid_launcher_url");
    return;
  }
  const { url, host, path } = request;

  if (host === "launch") {
    await launchByAlias(path);
    return;
  }

  // 拾木空间 OAuth 回调（qookix://oauth/callback?code=..&state=..）
  if (host === "oauth" && path === "callback") {
    await handleShimuCallback(url);
    return;
  }

  // LittleSkin OAuth2 回调（qookix://oauth/littleskin/callback?code=..&state=..）
  if (host === "oauth" && path === "littleskin/callback") {
    await handleYggOauthCallback(url);
    return;
  }

  // 下载中心是右抽屉而非独立页面，单独处理
  if (host === "downloads") {
    openDownloadsDrawer();
    devLog("[deeplink] 已打开下载抽屉");
    return;
  }

  // 局域网同步配对（qookix://lan/pair?host=192.168.x.x&port=8765&token=xxx）
  // 桌面端收到说明是另一台 PC 发来的配对请求，跳转到设置页局域网同步面板。
  if (host === "lan") {
    await router.push("/settings");
    return;
  }

  const route = Object.prototype.hasOwnProperty.call(PAGE_ROUTES, host) ? PAGE_ROUTES[host] : undefined;
  if (route) {
    await router.push(route);
    devLog("[deeplink] 已跳转:", route);
    return;
  }
  // 非页面命令：把 host 当作实例别名处理（qookix://<别名> 是
  // qookix://launch/<别名> 的便捷写法）
  await launchByAlias(host);
}

/** 拾木空间 OAuth 回调：换 token + 提示结果（登录窗口会自行监听状态收起） */
async function handleShimuCallback(url: URL) {
  const store = useShimuStore();
  try {
    const res = await store.handleCallback(url.toString());
    if (res === "ignored") return;
    if (res === "denied") {
      notifyWarning(i18n.global.t("shimu.authCancelled"));
      return;
    }
    notifySuccess(i18n.global.t("shimu.loginSuccess"));
  } catch (e) {
    notifyError(shimuErrorMessage(e));
  }
}

/** LittleSkin OAuth2 回调：换 token + 拉角色（单角色直接添加，多角色交给前端选择） */
async function handleYggOauthCallback(url: URL) {
  const accounts = useAccountsStore();
  try {
    const res = await accounts.handleYggOauthCallback(url);
    if (res === "ignored") return;
    if (res === "denied") {
      notifyWarning(i18n.global.t("yggLogin.oauthDenied"));
      return;
    }
    // 多角色：store 已把列表放进 yggOauthResult，弹窗会切到角色选择
    if (accounts.yggOauthResult) {
      notifySuccess(i18n.global.t("yggLogin.oauthSelectProfile"));
    }
    // 单/自动角色：store 已设置 msSuccess，AccountDrawer 据此收起弹窗并提示
  } catch (e) {
    notifyError(String(e));
  }
}

/** 按别名查找实例并启动 */
async function launchByAlias(alias: string) {
  const a = alias.trim().toLowerCase();
  if (!a) {
    notifyWarning(i18n.global.t("deepLink.missingAlias"));
    return;
  }
  try {
    const instances = useInstancesStore();
    await instances.load();
    const inst = instances.instances.find((i) => (i.alias ?? "").toLowerCase() === a);
    if (!inst) {
      notifyError(i18n.global.t("deepLink.instanceNotFound", { alias: a }));
      return;
    }
    await api.launchInstance(inst.id);
    notifySuccess(i18n.global.t("deepLink.launching", { name: inst.name }));
  } catch (e) {
    notifyError(i18n.global.t("deepLink.launchFailed", { error: String(e) }));
  }
}

/** 在应用入口调用一次；冷启动与运行中的唤起都会触发 */
export async function initDeepLink(scope: ReturnType<typeof createTauriListenerScope>) {
  // 去重闸：同一 URL 在短窗口内只处理一次。
  // 事件可能从多条路径到达（冷启动回放 + single-instance 转发 + 钩子转发），
  // 每条都合法但会导致实例被启动多次（实测同一链接连开三个游戏）。
  let lastUrl = "";
  let lastTs = 0;
  try {
    await scope.observe(onOpenUrl, (urls) => {
      devLog("[deeplink] launcher_urls_received", urls.length);
      const now = Date.now();
      for (const u of urls) {
        if (u === lastUrl && now - lastTs < 2000) {
          devLog("[deeplink] duplicate_launcher_url");
          continue;
        }
        lastUrl = u;
        lastTs = now;
        void handleUrl(u).catch(() => devWarn("[deeplink] launcher_dispatch_failed"));
      }
    });
    devLog("[deeplink] 监听已注册");
  } catch {
    devError("[deeplink] listener_registration_failed");
  }
}
