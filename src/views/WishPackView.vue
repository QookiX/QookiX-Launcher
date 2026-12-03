<script setup lang="ts">
import { computed, ref, watch, onMounted, onUnmounted, nextTick } from "vue";
import { marked } from "marked";
import DOMPurify from "dompurify";
import { useRouter, useRoute } from "vue-router";
import { NButton, NCheckbox, NInput, NInputNumber, NModal, NSelect } from "naive-ui";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { api } from "../api";
import { suppressCrashDialog } from "../composables/crashDialog";

interface WishMod {
  platform: string;
  id: string;
  name_zh?: string;
  name_en?: string;
  downloads?: number;
  reason?: string;
  required?: boolean;
  /** 服务端编排角色：core/addon/theme/util/infra/optimize/dep */
  group?: string;
  deps?: string[];
}

const GROUP_ORDER = ["core", "addon", "theme", "util", "infra", "optimize", "dep"];
const GROUP_LABELS: Record<string, string> = {
  core: "玩法核心",
  addon: "玩法扩展",
  theme: "配套模组",
  util: "实用工具",
  infra: "配方查看",
  optimize: "性能优化",
  dep: "必需前置",
};

interface WishPack {
  name: string;
  mc?: string;
  loader?: string;
  difficulty?: string;
  mods: WishMod[];
  warnings?: string[];
  keywords?: string[];
  steps?: string[];
  estimated?: { mod_count?: number; ram_gb?: number; download_mb?: number };
}

interface WishFixResult {
  strategy?: "add_dependencies" | "remove_incompatible" | "remove_conflict" | "none";
  remove: { platform: string; id: string; name: string; required?: boolean }[];
  add: string[];
  explanation: string;
}

interface ChatMsg {
  role: "user" | "assistant";
  content: string;
}

interface ClarifyAsk {
  question: string;
  options: string[];
  allow_free: boolean;
}

interface WishHistoryItem {
  id: string;
  created_at: number;
  updated_at: number;
  name: string;
  mc: string;
  loader: string;
  prompt: string;
  pack: WishPack;
  messages: ChatMsg[];
  instance_id: string | null;
  fix_log?: string[];
}

const SESSION_KEY = "qookix-wish-session-v1";

function saveSession() {
  try {
    localStorage.setItem(SESSION_KEY, JSON.stringify({
      prompt: prompt.value, mc: mc.value, loader: loader.value,
      pack: pack.value, chosen: [...chosen.value],
      chatMessages: chatMessages.value, fixLog: fixLog.value,
      historyId: currentHistoryId.value, createdAt: currentCreatedAt.value,
      instance: currentInst.value, phase: phase.value, refineReply: refineReply.value,
      autoFix: autoFix.value, chatOpen: chatOpen.value,
      chatBusy: chatBusy.value, pendingQuestion: pendingQuestion.value,
      clarifyEnabled: clarifyEnabled.value, maxClarify: maxClarify.value,
      askedClarify: askedClarify.value, clarifyNotes: clarifyNotes.value,
      pendingAsk: pendingAsk.value,
    }));
  } catch {}
}

function restoreSession() {
  try {
    const raw = localStorage.getItem(SESSION_KEY);
    if (!raw) return;
    const s = JSON.parse(raw);
    if (typeof s.prompt === "string") prompt.value = s.prompt;
    if (typeof s.mc === "string") mc.value = s.mc;
    if (typeof s.loader === "string") loader.value = s.loader;
    if (s.pack) pack.value = s.pack;
    if (Array.isArray(s.chosen)) chosen.value = new Set(s.chosen);
    if (Array.isArray(s.chatMessages)) chatMessages.value = s.chatMessages;
    if (Array.isArray(s.fixLog)) fixLog.value = s.fixLog;
    currentHistoryId.value = s.historyId || "";
    currentCreatedAt.value = s.createdAt || 0;
    currentInst.value = s.instance || null;
    phase.value = s.phase || "";
    refineReply.value = s.refineReply || "";
    if (typeof s.autoFix === "boolean") autoFix.value = s.autoFix;
    if (typeof s.chatOpen === "boolean") {
      chatOpen.value = s.chatOpen;
      layoutCollapsed.value = !s.chatOpen;
    }
    if (typeof s.chatBusy === "boolean") chatBusy.value = s.chatBusy;
    pendingQuestion.value = s.pendingQuestion || "";
    if (typeof s.clarifyEnabled === "boolean") clarifyEnabled.value = s.clarifyEnabled;
    if (typeof s.maxClarify === "number") maxClarify.value = Math.min(5, Math.max(1, s.maxClarify));
    askedClarify.value = s.askedClarify || 0;
    clarifyNotes.value = Array.isArray(s.clarifyNotes) ? s.clarifyNotes : [];
    pendingAsk.value = s.pendingAsk || null;
  } catch {}
}

// 网络拉取失败时的兜底；正常情况下用 version manifest 里的全部正式版。
const MC_VERSIONS = ["1.21.4", "1.21.1", "1.20.6", "1.20.1", "1.19.2", "1.18.2", "1.16.5", "1.12.2"];
const versions = ref<string[]>(MC_VERSIONS);
const versionOptions = computed(() => versions.value.map((v) => ({ label: v, value: v })));
const loaderOptions = [
  { label: "NeoForge", value: "neoforge" },
  { label: "Fabric", value: "fabric" },
  { label: "Forge", value: "forge" },
  { label: "Quilt", value: "quilt" },
];

onMounted(async () => {
  restoreSession();
  try {
    const manifest = await api.getVersionManifest();
    const list = manifest.versions
      .filter((v) => v.type === "release" && /^\d+\.\d+(\.\d+)?$/.test(v.id))
      .sort((a, b) => b.releaseTime.localeCompare(a.releaseTime))
      .map((v) => v.id);
    if (list.length) versions.value = list;
  } catch {
    // 离线时用兜底列表
  }
  await loadHistory();
  void loadLlmInfo();
  void loadQuota();
  const hid = String(route.query.history || "");
  if (hid) {
    const hit = historyItems.value.find((h) => h.id === hid);
    if (hit) restoreHistory(hit);
  }
  // 上次请求发出后切走页面导致组件卸载：结果没落盘，回来自动重发一次
  if (pendingQuestion.value) {
    const q = pendingQuestion.value;
    chatBusy.value = false;
    void chatSend(q);
  }
});

const prompt = ref("");
const mc = ref("1.21.1");
const loader = ref("neoforge");
const loading = ref(false);
const pack = ref<WishPack | null>(null);
const chosen = ref<Set<string>>(new Set());

// 清单按服务端给的角色分组展示：用户一眼能看出哪些是玩法、哪些是必需前置，
// 而不是一长串平铺的模组名。
const modGroups = computed(() => {
  const p = pack.value;
  if (!p) return [] as { key: string; label: string; mods: WishMod[] }[];
  const map = new Map<string, WishMod[]>();
  for (const m of p.mods) {
    const g = m.group || "theme";
    if (!map.has(g)) map.set(g, []);
    map.get(g)!.push(m);
  }
  return GROUP_ORDER.filter((g) => map.has(g)).map((g) => ({
    key: g,
    label: GROUP_LABELS[g] || g,
    mods: map.get(g)!,
  }));
});

const installing = ref(false);
const cancelled = ref(false);
const router = useRouter();
const route = useRoute();
const progress = ref({ done: 0, total: 0, text: "" });
const failed = ref<string[]>([]);
const errorMsg = ref("");

const refineInput = ref("");
const refining = ref(false);
const refineReply = ref("");

const autoFix = ref(true);
const verifying = ref(false);
const phase = ref("");
const fixLog = ref<string[]>([]);
const removedTotal = ref(0);
const currentInst = ref<{ id: string } | null>(null);

const chatOpen = ref(true);
// 网格列的收起要等对话栏淡出动画结束后再做：否则 aside 还在 DOM 里
// 就被挤到第二行，看起来就是"闪一下"。展开时反过来，先撑开列再淡入。
const layoutCollapsed = ref(false);
// 审计会话 ID：同一次许愿流程的所有服务端调用串成一条审计记录
const wishSessionId = ref("");
function ensureWishSession(): string {
  if (!wishSessionId.value) {
    wishSessionId.value = typeof crypto !== "undefined" && crypto.randomUUID
      ? crypto.randomUUID().replace(/-/g, "")
      : `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
  }
  return wishSessionId.value;
}
const chatMessages = ref<ChatMsg[]>([]);
const chatInput = ref("");
const chatBusy = ref(false);
const pendingQuestion = ref("");

const clarifyEnabled = ref(true);
const maxClarify = ref(2);
const askedClarify = ref(0);
const clarifyNotes = ref<string[]>([]);
const pendingAsk = ref<ClarifyAsk | null>(null);

const historyOpen = ref(false);
const clearHistoryArmed = ref(false);
const historyItems = ref<WishHistoryItem[]>([]);
const currentHistoryId = ref("");
const currentCreatedAt = ref(0);

let unlisteners: Array<() => void> = [];

watch(
  [prompt, mc, loader, pack, chosen, chatMessages, fixLog, currentHistoryId,
   currentCreatedAt, currentInst, phase, refineReply, autoFix, chatOpen,
   clarifyEnabled, maxClarify, askedClarify, clarifyNotes, pendingAsk],
  () => saveSession(),
  { deep: true },
);

// 发出消息、收到回复、进入/退出「思考中」时都滚到底部
watch(
  [() => chatMessages.value.length, chatBusy, chatOpen],
  () => scrollChatToBottom(),
);

onUnmounted(() => {
  unlisteners.forEach((fn) => fn());
  unlisteners = [];
});

const modKey = (m: WishMod) => `${m.platform}:${m.id}`;

// 聊天正文支持 Markdown（加粗/列表/代码/链接），消毒后才渲染，避免模型输出注入 HTML。
function renderChatMarkdown(text: string): string {
  const html = marked.parse(text || "", { async: false }) as string;
  return DOMPurify.sanitize(html, { ADD_ATTR: ["target", "rel"] });
}

const chatMessagesEl = ref<HTMLElement | null>(null);
function scrollChatToBottom() {
  void nextTick(() => {
    const el = chatMessagesEl.value;
    if (el) el.scrollTop = el.scrollHeight;
  });
}

// 服务端依赖表只覆盖热门模组，长尾模组的必需前置由客户端按需抓取补齐。
// 按 loader 生态过滤：neoforge/forge 清单不能混进 fabric/quilt 系前置。
function depLoaderSafe(slug: string, loader: string): boolean {
  const s = slug.toLowerCase();
  const fabricOnly = s.startsWith("fabric") || s.startsWith("forgified-fabric") ||
    s.startsWith("connector") || s === "sinytra-connector" || s === "forgegfal-api" ||
    s === "fabricloader" || s === "fabric-loader";
  const forgeOnly = s.startsWith("forge") && !s.startsWith("forgified");
  const fam = loader.toLowerCase();
  if (fam === "neoforge" || fam === "forge") return !fabricOnly;
  if (fam === "fabric" || fam === "quilt") return !forgeOnly;
  return true;
}

// 不能用 versions[0]：镜像/官方返回顺序不保证按 loader 排，
// 装错平台的 mod 会在启动时报一堆 fabric_api_* MISSING。
// 也不能用 find(isRelease)：它取"列表里第一个 release"，列表顺序一旦不是
// 最新在前，就会装到几个月前的旧版本（实测 create 被装成 6.0.0，而当时最新
// 已经是 6.0.10，附属模组要求 6.0.4+，装完直接启动失败）。这里按发布时间倒序。
function pickCompatibleVersion(all: any[], loader: string): any | null {
  const want = loader.toLowerCase();
  const compatible = all.filter((x) => (x.loaders || []).some((l: string) => l.toLowerCase() === want)
    || !(x.loaders || []).length);
  if (!compatible.length) return null;
  // alpha/beta 不能当正式版装：EnderIO 8.0.4-alpha 会带 Regilite.alpha
  // 和 neoforge 本体抢同一个 JPMS 模块，启动直接 ResolutionException。
  // 优先 release，没有 release 才退而求其次（有些模组只有 beta/alpha）。
  const isRelease = (v: any) => {
    const t = String(v.version_type ?? "").toLowerCase();
    return t === "release" || t === "";
  };
  const releases = compatible.filter(isRelease);
  const pool = (releases.length ? releases : compatible).slice();
  pool.sort((a, b) => String(b.date_published || "").localeCompare(String(a.date_published || "")));
  return pool[0];
}

// 自动修复时绝对不能装的模组。注意这里的每一条都是实测踩过的：
// - forgified-fabric-api 自带 forgified-fabric-loader，会在 NeoForge 之上再起
//   一层 Loader，把 neoforge 本体的 mod 元数据吃掉（日志里直接 Mod ID
//   'neoforge' ... [MISSING]），所有声明 neoforge 依赖的模组全部加载失败。
// - fabric_* MODULE MISSING 的正确处置是删掉引入 Fabric 的那个模组，
//   而不是补桥接层。
const WISH_NEVER_ADD = new Set([
  "forgified-fabric-api", "forgified-fabric-loader", "fabric-api", "fabric-loader",
  "sinytra-connector", "connector", "connector-extras",
  "iris-flw-compat", "iris", "oculus", "euphoria-patches", "iris-flywheel-compat",
  "biolith",
  // Modrinth 上的 flywheel 项目只有 2022 年的 1.18/1.19 forge 版本，装进
  // 1.21.1 必崩。Create 6.x 的 flywheel 已经由 jarjar 内嵌在 create 包里。
  "flywheel",
]);

// 生成清单后预检：索引库是项目级标签（比如 DungeonZ 标着 fabric,neoforge + 1.21.1），
// 但具体某个 mc+loader 组合可能根本没有版本。提前查一次真实版本，把这类"假适配"
// 从清单剔除，避免装的时候才发现没有适配版本。
async function pruneUnavailableMods(p: WishPack, mcVer: string, ld: string): Promise<string[]> {
  const dropped: string[] = [];
  // 并发 6 路：整份清单三十个模组，串行查要十几秒，用户点完生成干等着。
  const flags: boolean[] = p.mods.map(() => true);
  let cursor = 0;
  const worker = async () => {
    while (true) {
      const i = cursor++;
      if (i >= p.mods.length) return;
      const m = p.mods[i];
      if (m.platform !== "modrinth") continue;
      try {
        const res = await api.projectVersions(m.platform, m.id, mcVer, ld, 0, false);
        flags[i] = !!pickCompatibleVersion(res.versions || [], ld);
      } catch (e) {
        // 404 和网络抖动是两回事：404 表示这个 project 在平台上压根不存在
        // （slug 拼错、已删除、或服务端目录里的脏数据），必须剔除；
        // 实测「appbot」就是 404，却被当成"网络问题"保留下来，装进去直接
        // 报 `Mod appbot requires botania ... not installed`。
        const msg = String(e).toLowerCase();
        flags[i] = !(msg.includes("404") || msg.includes("not found"));
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(6, p.mods.length) }, () => worker()));
  let kept: WishMod[] = [];
  p.mods.forEach((m, i) => {
    if (flags[i]) kept.push(m);
    else dropped.push(m.name_zh || m.name_en || m.id);
  });

  // 第二轮：必需前置在这个版本组合下能不能装上。
  // 光看"我自己有没有版本"不够——实测「appbot 自己有版本，但它要的 botania
  // 在 1.21.1/neoforge 一个版本都没有」，装进去启动必崩在 pre-init：
  //   Mod appbot requires botania 454-SNAPSHOT or above, Currently not installed
  const available = new Set(kept.map((m) => m.id));
  const depBroken = new Set<string>();
  {
    let cursor2 = 0;
    const worker2 = async () => {
      while (true) {
        const i = cursor2++;
        if (i >= kept.length) return;
        const m = kept[i];
        if (m.platform !== "modrinth") continue;
        try {
          const deps = (await api.projectDependencies(m.platform, m.id, "")) || [];
          for (const d of deps) {
            if (String(d.dependencyType) !== "required" || !d.slug) continue;
            // 清单里已经有的前置，第一轮早就验过它的可用性
            if (available.has(d.slug)) continue;
            let ok = true;
            try {
              const r = await api.projectVersions("modrinth", d.slug, mcVer, ld, 0, false);
              ok = !!pickCompatibleVersion(r.versions || [], ld);
            } catch (e) {
              const msg = String(e).toLowerCase();
              ok = !(msg.includes("404") || msg.includes("not found"));
            }
            if (!ok) {
              depBroken.add(m.id);
              break;
            }
          }
        } catch {
          // 单个模组查依赖失败不影响整体，装完还有依赖体检兜底
        }
      }
    };
    await Promise.all(Array.from({ length: Math.min(6, kept.length) }, () => worker2()));
  }
  if (depBroken.size) {
    const next: WishMod[] = [];
    for (const m of kept) {
      if (depBroken.has(m.id)) dropped.push(m.name_zh || m.name_en || m.id);
      else next.push(m);
    }
    kept = next;
  }

  p.mods = kept;
  if (dropped.length) {
    p.warnings = [...(p.warnings || []),
      `已剔除 ${dropped.length} 个在 ${mcVer} / ${ld} 下装不了的模组：${dropped.join("、")}`];
  }
  return dropped;
}

// ---------- 装完的版本体检 ----------
// Modrinth API 的 dependencies 只有 project_id、没有 version_id，靠接口判断不出
// 「这个附属要核心的哪个版本」。真实约束写在 jar 的 mods.toml 里，所以只能装完后
// 读回来比对，发现不满足就把被依赖方升到满足范围的最新版。
// 实测场景：create-central-kitchen 要求 create >= 6.0.10，而客户端装成了 6.0.0，
// 启动直接崩在 mixin；JEI 太老时 create 的集成插件 NoClassDefFoundError。

function normModId(s: string): string {
  return String(s || "").toLowerCase().replace(/[-_]/g, "");
}

// 版本号有两种写法：`6.0.10+mc1.21.1`（+ 后是构建元数据）和
// `1.21-2.2.1`（横线前是 MC 版本，后面才是模组版本）。
// 不能对 `-` 直接 split 取第一段，否则 `1.21-2.2.1` 和 `1.21-3.3.0`
// 都会被解析成 `1.21` 而被判相等——Supplementaries 要 moonlight 3.3.0
// 以上、我们装了 2.2.1 就是这么漏掉的。
function verParts(v: string): number[] {
  let core = String(v || "").trim().split("+")[0];
  const i = core.lastIndexOf("-");
  if (i > 0) {
    const head = core.slice(0, i);
    const tail = core.slice(i + 1);
    if (/^\d/.test(head) && /^\d/.test(tail) && /\d/.test(tail)) core = tail;
  }
  return core.split(".").map((x) => parseInt(x, 10) || 0);
}

function verCmp(a: string, b: string): number {
  const pa = verParts(a);
  const pb = verParts(b);
  const n = Math.max(pa.length, pb.length);
  for (let i = 0; i < n; i++) {
    const x = pa[i] ?? 0;
    const y = pb[i] ?? 0;
    if (x !== y) return x > y ? 1 : -1;
  }
  return 0;
}

// 判断版本是否落在 Maven 风格的范围里：[1.0,2.0) / [1.0,) / (,2.0] / 单值 / *
function verInRange(ver: string, range: string): boolean {
  const r = String(range || "").trim();
  if (!r || r === "*") return true;
  const blocks = r.match(/[[(][^\])]*[\])]/g);
  if (blocks && blocks.length) {
    return blocks.some((p) => {
      const loInclusive = p.startsWith("[");
      const hiInclusive = p.endsWith("]");
      const [rawLo, rawHi] = p.slice(1, -1).split(",");
      const lo = (rawLo || "").trim();
      const hi = (rawHi || "").trim();
      if (lo) {
        const c = verCmp(ver, lo);
        if (loInclusive ? c < 0 : c <= 0) return false;
      }
      if (hi) {
        const c = verCmp(ver, hi);
        if (hiInclusive ? c > 0 : c >= 0) return false;
      }
      return true;
    });
  }
  if (r.startsWith(">=")) return verCmp(ver, r.slice(2)) >= 0;
  if (r.startsWith("<=")) return verCmp(ver, r.slice(2)) <= 0;
  if (r.startsWith(">")) return verCmp(ver, r.slice(1)) > 0;
  if (r.startsWith("<")) return verCmp(ver, r.slice(1)) < 0;
  if (r.includes("x")) {
    const pre = r.split("x")[0].replace(/\.$/, "");
    return String(ver).startsWith(pre);
  }
  return verCmp(ver, r) === 0;
}

function slugForModId(modId: string, mods: WishMod[]): string | null {
  const n = normModId(modId);
  const hit = mods.find((m) => normModId(m.id) === n || normModId(m.name_en || "") === n);
  return hit ? hit.id : null;
}

interface VersionMismatch {
  modId: string;
  have: string;
  requirement: string;
  requiredBy: string;
}

async function alignModVersions(
  instId: string,
  mcVer: string,
  ld: string,
  mods: WishMod[],
): Promise<string[]> {
  const log: string[] = [];
  for (let round = 0; round < 2; round++) {
    // 复用 deps::check 的体检结果（versionMismatch），不另扫一遍 mods 目录：
    // 它已经解析过 jar 的 mods.toml，也处理了 jarjar 内嵌（找不到提供方的不报）。
    const report = (await api.checkDependencies(instId)) as {
      versionMismatch?: VersionMismatch[];
    };
    const bad = report?.versionMismatch || [];
    if (!bad.length) return log;

    const seen = new Set<string>();
    let changed = false;
    for (const b of bad) {
      const key = `${normModId(b.modId)}|${b.requirement}`;
      if (seen.has(key)) continue;
      seen.add(key);
      const slug = slugForModId(b.modId, mods);
      if (!slug) {
        log.push(`⚠ ${b.requiredBy} 要求 ${b.modId} ${b.requirement}，当前 ${b.have}，清单里没有这一项，需手动处理`);
        continue;
      }
      const res = await api.projectVersions("modrinth", slug, mcVer, ld, 0, false);
      const cands = (res.versions || [])
        .filter((v: any) => (v.loaders || []).some((x: string) => x.toLowerCase() === ld.toLowerCase()))
        .filter((v: any) => verInRange(String(v.version_number || ""), b.requirement))
        .sort((a: any, c: any) =>
          String(c.date_published || "").localeCompare(String(a.date_published || "")),
        );
      const pick = cands[0];
      if (!pick) {
        log.push(`⚠ ${b.requiredBy} 要求 ${b.modId} ${b.requirement}，但找不到满足范围的版本（当前 ${b.have}）`);
        continue;
      }
      if (verCmp(String(pick.version_number || ""), b.have) <= 0) continue;
      await api.installContent(instId, "modrinth", slug, pick.id, "mod");
      log.push(`↑ ${b.modId} ${b.have} → ${pick.version_number}（${b.requiredBy} 要求 ${b.requirement}）`);
      changed = true;
    }
    if (!changed) return log;
  }
  return log;
}

// 中文名里可能带多个别名（"鞘翅插槽 / 鞘翅槽位"），列表里只显示第一个，
// 完整名字留在 title 上，避免一行里出现两个斜杠让人以为装了两个模组。
function displayName(m: WishMod): string {
  const raw = m.name_zh || m.name_en || m.id;
  const i = raw.indexOf(" / ");
  return i > 0 ? raw.slice(0, i) : raw;
}

function toggle(m: WishMod) {
  const key = modKey(m);
  const next = new Set(chosen.value);
  next.has(key) ? next.delete(key) : next.add(key);
  chosen.value = next;
}

// ---- 今日生成额度 ----
// 服务端每天给 50 次机会（失败不计，只有生成成功才 +1）；白名单账号不限次。
const quota = ref<{ used: number; limit: number; unlimited: boolean } | null>(null);

const quotaText = computed(() => {
  const q = quota.value;
  if (!q) return "每个自然日 50 次生成机会。";
  if (q.unlimited) return `今日已生成 ${q.used} 次（你的账号不限次数）。`;
  const left = Math.max(0, q.limit - q.used);
  return `今日剩余 ${left} / ${q.limit} 次。`;
});

async function loadQuota() {
  try {
    quota.value = await invoke<{ used: number; limit: number; unlimited: boolean }>("wish_quota");
  } catch {
    // 未登录或网络失败时不显示具体数字，避免误导
    quota.value = null;
  }
}

// ---- 使用自定义 API 生成（复用设置里的那套凭据）----
// 凭据直接用「设置 → 翻译与 AI 模型 → 自定义 API（OpenAI 兼容）」那一套，不另存一份：
// 用户已经为翻译填过 DeepSeek/OpenAI 的地址和 Key，同一个 Key 填两遍只会两处不一致。
// 勾上之后整份清单由本机直接调用的模型生成，需求和 Key 都不经过 QookiX 服务器。
const ownModel = ref(false);
const llmReady = ref(false);
const llmLabel = ref("");

// 跳到设置页并定位到「翻译与 AI 模型」那张卡片
function openTranslateSettings() {
  router.push({ path: "/settings", query: { tab: "content", card: "content-translate" } });
}

async function loadLlmInfo() {
  try {
    const s = (await api.getSettings()) as unknown as Record<string, unknown>;
    const custom = String(s.translate_provider || "") === "custom";
    const base = String(s.translate_api_base || "");
    const model = String(s.translate_api_model || "");
    llmReady.value = custom && !!base && !!model && !!s.translate_api_key_set;
    llmLabel.value = llmReady.value ? [base, model].filter(Boolean).join(" · ") : "";
    // 配置被撤销时自动退出本地模式，避免点生成才报错
    if (!llmReady.value) ownModel.value = false;
  } catch {
    // 读不到就按未配置处理，不影响服务端生成
  }
}

async function generate(keepChat = false) {
  if (!prompt.value.trim()) return;
  loading.value = true;
  errorMsg.value = "";
  failed.value = [];
  fixLog.value = [];
  refineReply.value = "";
  refineInput.value = "";
  if (!keepChat) chatMessages.value = [];
  try {
    let p: WishPack;
    if (ownModel.value) {
      p = await invoke<WishPack>("wish_generate_local", {
        prompt: prompt.value,
        mc: mc.value,
        loader: loader.value,
        limit: 25,
      });
    } else {
      p = await invoke<WishPack>("wish_generate", {
        prompt: prompt.value,
        mc: mc.value,
        loader: loader.value,
        session_id: ensureWishSession(),
      });
    }
    await pruneUnavailableMods(p, p.mc || mc.value, p.loader || loader.value);
    pack.value = p;
    chosen.value = new Set(p.mods.map(modKey));
    clarifyNotes.value = [];
    askedClarify.value = 0;
    pendingAsk.value = null;
    currentHistoryId.value = "";
    currentCreatedAt.value = 0;
    void saveHistory();
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    loading.value = false;
    saveSession();
    // 只有服务端路径会消耗额度，但统一刷新一次更省心（本地路径数字不变）
    void loadQuota();
  }
}

// 执行一条清单修改指令（上方「继续修改」输入框和右侧聊天框共用）
async function applyRefineInstruction(instruction: string): Promise<string> {
  if (!pack.value || !instruction.trim()) return "";
  const previous = new Set(pack.value.mods.map(modKey));
  const wasChosen = new Set(chosen.value);
  const res = await invoke<{ pack: WishPack; reply: string }>("wish_refine", {
    prompt: prompt.value,
    instruction,
    pack: pack.value,
    session_id: ensureWishSession(),
  });
  await pruneUnavailableMods(res.pack, res.pack.mc || mc.value, res.pack.loader || loader.value);
  pack.value = res.pack;
  // 保留的模组沿用原来的勾选状态，新补的默认勾选
  chosen.value = new Set(
    res.pack.mods.filter((m) => {
      const key = modKey(m);
      return !previous.has(key) || wasChosen.has(key);
    }).map(modKey),
  );
  refineReply.value = res.reply;
  void saveHistory();
  return res.reply;
}

// 聊天框统一入口：把自然语言映射到左侧按钮动作。返回 true 表示已处理。
async function handleChatAction(text: string): Promise<string> {
  if (!pack.value) return "";
  const t = text.trim();
  if (/取消(安装|下载|任务)?|停下|停止安装/.test(t)) {
    cancelInstallFlow();
    return "已发送取消指令。";
  }
  if (/打开(实例|详情|游戏目录)|看实例/.test(t) && currentInst.value?.id) {
    openInstance();
    return "正在打开实例详情…";
  }
  if (/(继续|再)(自动)?(修|检查|诊断)|重新检查|接着修/.test(t) && currentInst.value?.id) {
    if (!verifying.value) await verifyAndFix(currentInst.value, true);
    return verifying.value ? "已开始继续自动修复，记录会持续更新在左侧。" : "正在自动修复中，请稍候。";
  }
  if (/(创建实例|安装|装一下|装上|开始装)/.test(t) && !installing.value) {
    void install();
    return "开始创建实例并安装，进度显示在左侧。";
  }
  if (/新建|重置|清空清单|重新开始/.test(t)) {
    resetWorkspace();
    return "已新建空白工作区。";
  }
  if (/历史|记录/.test(t)) {
    historyOpen.value = true;
    return "已打开历史记录。";
  }
  if (/(关闭|不要|禁用|取消).{0,4}(自动检查|自动修复)|(自动检查|自动修复).{0,4}(关掉|关闭|不要)/.test(t)) {
    autoFix.value = false;
    return "已关闭装完自动检查。";
  }
  if (/(开启|打开|启用|要).{0,4}(自动检查|自动修复)/.test(t)) {
    autoFix.value = true;
    return "已开启装完自动检查。";
  }
  return "";
}

// 聊天里出现这些动词时，视为要改清单而不是单纯问答
function isModifyIntent(text: string): boolean {
  // 有清单时，聊天里说「加一点」「去掉 xx」「换成 xx」基本都是要改清单，
  // 不做第二个名词条件，否则「建筑类的科技类的，再加一点」会被漏掉。
  // 但「会不会增加内存？」这类疑问句仍走只读问答。
  if (/[吗么]|[？?]$/.test(text)) return false;
  return /(加|添|删|去[掉除]|移除|换|替换|改|调整|缩|扩|减|增|不要|保留|改成|控制在|限制在|放宽)/.test(text);
}

async function refine() {
  if (!pack.value || !refineInput.value.trim()) return;
  refining.value = true;
  errorMsg.value = "";
  const instruction = refineInput.value.trim();
  try {
    await applyRefineInstruction(instruction);
    refineInput.value = "";
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    refining.value = false;
  }
}

async function generateWithTrace(finalPrompt: string) {
  prompt.value = finalPrompt;
  await generate(true);
  const p = pack.value;
  if (p) {
    const trace = (p.steps || []).map((s, i) => `${i + 1}. ${s}`).join("\n");
    chatMessages.value.push({
      role: "assistant",
      content: `已生成清单，左侧同步显示。\n\n执行轨迹：\n${trace}\n\n共 ${p.mods.length} 个模组。`,
    });
  } else {
    chatMessages.value.push({ role: "assistant", content: `生成失败：${errorMsg.value || "未知错误"}` });
  }
}

async function runClarifyOrGenerate() {
  if (clarifyEnabled.value && askedClarify.value < maxClarify.value) {
    const ask = await invoke<{ need_ask: boolean; question: string; options: string[]; allow_free: boolean }>(
      "wish_clarify",
      {
        prompt: prompt.value,
        mc: mc.value,
        loader: loader.value,
        notes: clarifyNotes.value,
        asked: askedClarify.value,
        maxQuestions: maxClarify.value,
        session_id: ensureWishSession(),
      },
    );
    if (ask.need_ask && ask.question && askedClarify.value < maxClarify.value) {
      askedClarify.value += 1;
      pendingAsk.value = {
        question: ask.question,
        options: ask.options?.length ? ask.options : ["轻量稳定", "内容丰富", "折中"],
        allow_free: ask.allow_free !== false,
      };
      chatMessages.value.push({ role: "assistant", content: `想先确认一下：${ask.question}` });
      saveSession();
      return;
    }
  }
  const notes = clarifyNotes.value.filter((x) => x.trim()).join("；");
  await generateWithTrace(notes ? `${prompt.value}\n补充：${notes}` : prompt.value);
}

async function answerClarify(answer: string, alreadyPushed = false) {
  const text = answer.trim();
  if (!text) return;
  if (!alreadyPushed) chatMessages.value.push({ role: "user", content: text });
  clarifyNotes.value.push(text);
  pendingAsk.value = null;
  chatBusy.value = true;
  pendingQuestion.value = text;
  saveSession();
  try {
    await runClarifyOrGenerate();
  } catch (e) {
    chatMessages.value.push({ role: "assistant", content: `澄清失败：${String(e).slice(0, 140)}` });
  } finally {
    chatBusy.value = false;
    pendingQuestion.value = "";
    saveSession();
  }
}

async function chatSend(override?: string) {
  const question = (override ?? chatInput.value).trim();
  if (!question || chatBusy.value) return;
  const last = chatMessages.value[chatMessages.value.length - 1];
  if (!(last?.role === "user" && last.content === question)) {
    chatMessages.value.push({ role: "user", content: question });
  }
  chatInput.value = "";
  chatBusy.value = true;
  pendingQuestion.value = question;
  saveSession();
  try {
    if (pendingAsk.value) {
      await answerClarify(question, true);
      return;
    }
    const actionReply = await handleChatAction(question);
    if (actionReply) {
      chatMessages.value.push({ role: "assistant", content: actionReply });
      return;
    }
    if (!pack.value) {
      prompt.value = question;
      clarifyNotes.value = [];
      askedClarify.value = 0;
      await runClarifyOrGenerate();
    } else if (isModifyIntent(question)) {
      // 聊天框里的「加/删/改模组」直接执行，而不是只回答让用户去点别的按钮
      const reply = await applyRefineInstruction(question);
      chatMessages.value.push({
        role: "assistant",
        content: reply ? `已按你的要求修改清单。\n\n${reply}` : "清单已按要求更新。",
      });
    } else {
      const history = chatMessages.value.slice(0, -1).slice(-6).map((m) => ({ role: m.role, content: m.content }));
      const answer = await invoke<string>("wish_chat", {
        question,
        pack: pack.value,
        crashSummary: fixLog.value.join("\n"),
        history,
        session_id: ensureWishSession(),
      });
      // 模型偶尔会幻觉"已调用工具/已修改"，它是只读的，拦截掉避免误导
      const clean = /已(调用|执行|修改|添加|删除|完成)/.test(answer)
        ? "我只是问答助手，不会直接改清单。你可以直接说「帮我加/删某个模组」，我会执行修改。"
        : answer;
      chatMessages.value.push({ role: "assistant", content: clean });
    }
  } catch (e) {
    chatMessages.value.push({ role: "assistant", content: `出错：${String(e).slice(0, 140)}` });
  } finally {
    chatBusy.value = false;
    pendingQuestion.value = "";
    saveSession();
    void saveHistory();
  }
}

async function loadHistory() {
  try {
    historyItems.value = await invoke<WishHistoryItem[]>("wish_history_list");
  } catch {
    historyItems.value = [];
  }
}

async function saveHistory() {
  if (!pack.value) return;
  const now = Math.floor(Date.now() / 1000);
  if (!currentHistoryId.value) {
    currentHistoryId.value = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
    currentCreatedAt.value = now;
  }
  const item: WishHistoryItem = {
    id: currentHistoryId.value,
    created_at: currentCreatedAt.value || now,
    updated_at: now,
    name: pack.value.name,
    mc: pack.value.mc || mc.value,
    loader: pack.value.loader || loader.value,
    prompt: prompt.value,
    pack: pack.value,
    messages: chatMessages.value,
    instance_id: currentInst.value?.id ?? null,
    fix_log: fixLog.value,
  };
  try {
    await invoke("wish_history_save", { item });
    await loadHistory();
  } catch {}
}

function restoreHistory(item: WishHistoryItem) {
  currentHistoryId.value = item.id;
  currentCreatedAt.value = item.created_at;
  pack.value = item.pack;
  prompt.value = item.prompt;
  mc.value = item.mc || "1.21.1";
  loader.value = item.loader || "neoforge";
  chatMessages.value = [...item.messages];
  currentInst.value = item.instance_id ? { id: item.instance_id } : null;
  chosen.value = new Set(item.pack.mods.map(modKey));
  fixLog.value = item.fix_log || [];
  refineReply.value = "";
  failed.value = [];
  errorMsg.value = "";
  historyOpen.value = false;
}

async function deleteHistory(id: string) {
  try {
    await invoke("wish_history_delete", { id });
  } catch {}
  if (currentHistoryId.value === id) {
    currentHistoryId.value = "";
    currentCreatedAt.value = 0;
  }
  await loadHistory();
}

async function clearChat() {
  if (chatBusy.value) return;
  chatMessages.value = [];
  chatInput.value = "";
  pendingQuestion.value = "";
  pendingAsk.value = null;
  clarifyNotes.value = [];
  askedClarify.value = 0;
  saveSession();
  if (currentHistoryId.value) await saveHistory();
}

async function clearAllHistory() {
  if (!clearHistoryArmed.value) {
    clearHistoryArmed.value = true;
    setTimeout(() => { clearHistoryArmed.value = false; }, 4000);
    return;
  }
  try {
    await invoke("wish_history_clear");
  } catch {}
  clearHistoryArmed.value = false;
  currentHistoryId.value = "";
  currentCreatedAt.value = 0;
  await loadHistory();
  saveSession();
}

function resetWorkspace() {
  wishSessionId.value = "";
  prompt.value = "";
  mc.value = "1.21.1";
  loader.value = "neoforge";
  pack.value = null;
  chosen.value = new Set();
  chatMessages.value = [];
  chatInput.value = "";
  chatBusy.value = false;
  pendingQuestion.value = "";
  pendingAsk.value = null;
  clarifyNotes.value = [];
  askedClarify.value = 0;
  fixLog.value = [];
  refineInput.value = "";
  refineReply.value = "";
  failed.value = [];
  errorMsg.value = "";
  phase.value = "";
  currentHistoryId.value = "";
  currentCreatedAt.value = 0;
  currentInst.value = null;
  installing.value = false;
  verifying.value = false;
  cancelled.value = false;
  chatOpen.value = true;
  layoutCollapsed.value = false;
  saveSession();
  if (route.query.history) router.replace({ path: "/toolbox/wish" });
}

// 启动阶段的致命错误特征。FML 在 pre-init 失败时会弹出「Error loading mods」
// 界面，但**进程不会退出**——用户必须手动点「退出游戏」，启动器才收得到
// launch://exit。这就是"卡在第 1 次自动检查不动"的原因。
// 所以不能只等退出事件，必须自己读日志判断。
const LAUNCH_FATAL_MARKS = [
  // 最精确的一条：FML 在 pre-load 阶段放弃时打的就是这个
  "Error during pre-loading phase",
  "Missing or unsupported mandatory dependencies",
  "Mod loading has failed",
  "Failed to load mods",
  "ModLoadingException",
  "A mod crashed on startup",
  "---- FML ERROR ----",
  // 具体到某条模组约束不满足，日志里通常是
  // Mod ID: 'botania', Requested by: 'appbot', Expected range: ...
  "Requested by: '",
];

// 真正进到主菜单才会打这条。用它省掉干等 90 秒。
const LAUNCH_READY_MARKS = ["Sound engine started", "OpenAL initialized"];

function scanLaunchLog(added: string): { fatal?: string; ready?: boolean } {
  for (const m of LAUNCH_FATAL_MARKS) {
    if (added.includes(m)) return { fatal: m };
  }
  for (const m of LAUNCH_READY_MARKS) {
    if (added.includes(m)) return { ready: true };
  }
  return {};
}

// 启动后同时做三件事：听退出/崩溃事件（快速路径）、轮询日志（兜住 FML 卡在
// 错误界面不退出）、90 秒兜底（什么都没检测到时按成功处理，免得一直挂着）。
function launchAndWatch(id: string): Promise<{ label: string; detail?: string } | null> {
  return new Promise((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let pollTimer: ReturnType<typeof setInterval> | null = null;
    let baseline = 0;
    let cleanup = () => {};
    const finish = (value: { label: string; detail?: string } | null) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(value);
    };
    (async () => {
      // 先记下启动前的日志长度：只看这之后新增的内容，否则上一次崩溃留下的
      // 报错行会被当成本次的问题，导致误判（尤其是修好之后重试的场景）。
      try {
        const pre = await invoke<string>("read_launch_log", { instanceId: id });
        baseline = pre.length;
      } catch {}
      const unExit = await listen<any>("launch://exit", (e) => {
        if (e.payload?.instanceId !== id) return;
        const code = e.payload.code;
        finish(code === 0 ? null : { label: `游戏非正常退出（退出码 ${code}）` });
      });
      const unCrash = await listen<any>("launch://crash", (e) => {
        if (e.payload?.instanceId !== id) return;
        const p = e.payload || {};
        // 把崩溃原因和摘录带出来，直接显示在自动检查记录里
        const parts = [p.reason, p.advice, p.excerpt].filter(Boolean).map(String);
        finish({
          label: p.title || "检测到崩溃",
          detail: parts.join("\n").slice(0, 3000),
        });
      });
      unlisteners.push(unExit, unCrash);
      cleanup = () => {
        unExit();
        unCrash();
        if (timer) clearTimeout(timer);
        if (pollTimer) clearInterval(pollTimer);
        unlisteners = unlisteners.filter((fn) => fn !== unExit && fn !== unCrash);
      };
      timer = setTimeout(async () => {
        // 90 秒兜底：轮询没抓到任何特征，再翻一次日志确认，然后按成功处理
        try {
          const raw = await invoke<string>("read_launch_log", { instanceId: id });
          const added = raw.length >= baseline ? raw.slice(baseline) : raw;
          const { fatal } = scanLaunchLog(added);
          if (fatal) {
            await invoke("stop_game").catch(() => {});
            finish({ label: `启动失败：${fatal}`, detail: extractErrorExcerpt(added) });
            return;
          }
        } catch {}
        finish(null);
      }, 90_000);
      try {
        await api.launchInstance(id);
      } catch (e) {
        finish({ label: `启动失败：${String(e).slice(0, 100)}` });
      }

      // 轮询日志：发现致命错误就主动结束进程并立刻进入修复，不必等用户手动关窗口；
      // 发现进主菜单的标志就马上收工，不用干等 90 秒。
      pollTimer = setInterval(async () => {
        if (settled) return;
        try {
          const raw = await invoke<string>("read_launch_log", { instanceId: id });
          // 日志被截断/轮转时长度会变小，这种情况直接扫全文
          const added = raw.length >= baseline ? raw.slice(baseline) : raw;
          const { fatal, ready } = scanLaunchLog(added);
          if (ready) {
            // 别急着判成功：实测弹着「Error loading mods」时，底层游戏仍会继续
            // 初始化，两秒后连 `Sound engine started` 都打出来了。fatal 通常
            // 写在它之前（扫描时已优先返回），但日志刷盘有毫秒级延迟，
            // 这里再等一轮确认没有 fatal 追上来才收工。
            setTimeout(async () => {
              if (settled) return;
              try {
                const again = await invoke<string>("read_launch_log", { instanceId: id });
                const tail = again.length >= baseline ? again.slice(baseline) : again;
                const againHit = scanLaunchLog(tail);
                if (againHit.fatal) {
                  await invoke("stop_game").catch(() => {});
                  finish({
                    label: `启动失败：${againHit.fatal}`,
                    detail: extractErrorExcerpt(tail),
                  });
                  return;
                }
              } catch {}
              finish(null);
            }, 2500);
            return;
          }
          if (fatal) {
            // FML 的错误界面不会自己退出，这里替用户点「退出游戏」
            await invoke("stop_game").catch(() => {});
            finish({ label: `启动失败：${fatal}`, detail: extractErrorExcerpt(added) });
          }
        } catch {
          // 单次读取失败忽略，下一轮继续
        }
      }, 2500);
    })();
  });
}

function extractErrorExcerpt(log: string): string {
  const hits = log.split(/\r?\n/).filter((line) =>
    /ERROR|Exception|Caused by|Requested by|Actual version|Mod ID|Missing|duplicate|reads more than one/i.test(line),
  );
  return hits.slice(-70).join("\n").slice(0, 7000);
}

// AI 经常把前置写成 "Geckolib 4.2.1 or newer" 这种带版本要求的话，
// 先剥成可查询的名字，再用别名表映射到 Modrinth slug。
const DEP_ALIASES: Record<string, string> = {
  "moonlight-lib": "moonlight", "moonlight": "moonlight",
  "farmers-delight": "farmers-delight", "farmer-s-delight": "farmers-delight",
  "cc-tweaked": "cc-tweaked", "cc-tweaked-computercraft": "cc-tweaked",
  "curios-api": "curios", "curios": "curios",
  "geckolib": "geckolib", "patchouli": "patchouli",
  "flywheel": "flywheel", "l2core": "l2core", "l2-library": "l2core",
  "createbigcannons": "createbigcannons", "create-big-cannons": "createbigcannons",
  "jei": "jei", "just-enough-items": "jei",
};
function normalizeDepName(raw: string): string {
  let s = raw.trim().toLowerCase();
  // 去掉 "x or newer" / ">= x" / 括号版本 等版本要求
  s = s.replace(/\s*(?:or newer|or later|or above|or higher)\b.*$/i, "");
  s = s.replace(/\s*[><=~^]+\s*[\d.].*$/i, "");
  s = s.replace(/\s+\d[\w.+-]*\b.*$/, ""); // 跟在名字后面的版本号
  s = s.replace(/\([^)]*\)/g, "");
  s = s.replace(/[’']/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
  return DEP_ALIASES[s] || s;
}

// AI 说"需要补前置"时真的装上：把 AI 给的名字规范化成 slug，按当前 mc/loader 查版本再安装。
async function installMissingDeps(inst: { id: string }, names: string[], mcVer: string, ld: string) {
  let added = 0;
  for (const raw of names) {
    // 加载器本体版本不是模组，不能当前置装
    if (/^(neo)?forge(\s|$)/i.test(raw.trim())) {
      fixLog.value.push(`前置 ${raw}：这是加载器版本要求，需要更新 NeoForge 本体，跳过`);
      continue;
    }
    const slug = normalizeDepName(raw);
    if (!slug) continue;
    // 桥接层/光影/跨生态前置一律不自动补：补进去只会把加载器搞坏。
    if (!depLoaderSafe(slug, ld) || WISH_NEVER_ADD.has(slug)) {
      fixLog.value.push(`前置 ${raw}：与 ${ld} 生态冲突或不该自动安装，跳过`);
      continue;
    }
    let projectId = slug;
    try {
      let res = await api.projectVersions("modrinth", projectId, mcVer, ld, 0, false);
      // 直查 slug 失败：按名字搜索，取第一个命中再试
      if (!(res.versions || []).length) {
        const q = slug.replace(/-/g, " ");
        const found = await api.browse("modrinth", q, "mod", "", 0, mcVer, ld, undefined, 5);
        const hit = (found.hits || []).find((h) => h.provider === "modrinth");
        if (!hit) {
          fixLog.value.push(`前置 ${raw}：搜索不到对应模组，跳过`);
          continue;
        }
        projectId = hit.id || hit.slug;
        res = await api.projectVersions("modrinth", projectId, mcVer, ld, 0, false);
      }
      const v = pickCompatibleVersion(res.versions || [], ld);
      if (!v) {
        fixLog.value.push(`前置 ${raw}：没有适配 ${mcVer} / ${ld} 的版本，跳过`);
        continue;
      }
      await api.installContent(inst.id, "modrinth", projectId, v.id, "mod");
      added += 1;
      fixLog.value.push(`已补前置：${raw}`);
    } catch {
      fixLog.value.push(`前置 ${raw}：自动安装失败，请手动安装`);
    }
  }
  return added;
}

// 前置补不上时，删掉依赖它的模组。
//
// 为什么必须有这一步：像 `appbot`（Applied Botanics）这种附属，它自己在
// 1.21.1/neoforge 有 alpha 版本能装，但它要的 `botania` 在该组合下**一个版本
// 都没有**。补前置永远补不上，而父模组又留在 mods 里，于是每次启动都崩在同
// 一行，修复链路一轮轮空转。删掉父模组是唯一能收敛的做法。
//
// 父模组从启动日志里的
//   Mod ID: 'botania', Requested by: 'appbot', Expected range: ...
// 解析出来（这是 FML 自己给的对应关系，比猜依赖可靠）。
async function removeDependentsOfMissingDeps(
  inst: { id: string },
  logText: string,
  missingDeps: string[],
): Promise<number> {
  const wanted = new Set(missingDeps.map((d) => String(d || "").toLowerCase()).filter(Boolean));
  const parents = new Set<string>();
  const re = /Mod ID: '([^']+)',\s*Requested by: '([^']+)'/g;
  let hit: RegExpExecArray | null;
  while ((hit = re.exec(logText))) {
    const dep = String(hit[1] || "").toLowerCase();
    const parent = String(hit[2] || "").toLowerCase();
    if (parent && (!wanted.size || wanted.has(dep))) parents.add(parent);
  }
  if (!parents.size) return 0;

  const content = await api.listContent(inst.id, "mod");
  let removed = 0;
  for (const item of content.items.filter((i) => i.exists)) {
    const rec = item.record;
    // 元数据里的 mod_id 可能为空，用文件名首段兜底：
    // appbot-1.6.0-alpha.3.jar → appbot
    const fromFile = String(rec.filename || "").toLowerCase().split(/[-_.]/)[0];
    const candidates = [
      String(rec.mod_id || "").toLowerCase(),
      String(rec.slug || "").toLowerCase(),
      fromFile,
    ].filter(Boolean);
    if (!candidates.some((c) => parents.has(c))) continue;
    await api.uninstallContent(inst.id, "mod", rec.filename);
    fixLog.value.push(
      `移除：${rec.cn_name || rec.name || rec.filename}（它要求的前置 ${[...wanted].join("、")} 在该版本下不存在）`,
    );
    removed += 1;
  }
  return removed;
}

async function applyFix(inst: { id: string }): Promise<boolean> {
  phase.value = "分析崩溃原因";
  try {
    const logs = await api.crashAnalysis(inst.id);
    let diag: any = null;
    if (logs.length) {
      diag = await api.analyzeCrash(inst.id, logs[0].filename).catch(() => null);
    }
    const content = await api.listContent(inst.id, "mod");
    const requiredKeys = new Set(
      (pack.value?.mods || []).filter((m) => m.required).map((m) => `${m.platform}:${m.id}`),
    );
    const installed = content.items
      .filter((i) => i.exists)
      .map((i) => i.record)
      .map((r) => ({
        platform: String(r.source || "").toLowerCase(),
        id: r.project_id || r.slug || r.filename,
        name: r.cn_name || r.name || r.filename,
        filename: r.filename,
        required: requiredKeys.has(`${String(r.source || "").toLowerCase()}:${r.project_id || ""}`),
      }));
    // 早期崩溃往往没有 crash-report；启动器捕获的 stdout/stderr 里才有真实堆栈。
    let diagTail = "";
    try {
      const launchLog = await invoke<string>("read_launch_log", { instanceId: inst.id });
      if (launchLog.trim()) diagTail = launchLog.slice(-12000);
    } catch {}
    if (!diagTail) {
      try {
        const dr = await api.collectDiagnostics(inst.id);
        diagTail = (dr.markdown || "").slice(-6000);
      } catch {}
    }

    // 本地快路径：JPMS 重复 neoforge 模块 = 某个 alpha/beta 版把 neoforge 本体重复打包。
    // 不依赖 AI 的 strategy（它可能保守地给 none），直接把测试版换成 release。
    const jpms = (diag?.causes || []).some((c: any) => c.id === "jpms_duplicate_neoforge")
      || /reads more than one module named neoforge/i.test(diagTail);
    if (jpms) {
      const suspects = installed
        .filter((m) => !m.required && /-(alpha|beta)[.\d-]*\.jar$/i.test(m.filename || ""))
        // alpha 比 beta 更容易抢 JPMS 模块，先处理
        .sort((a, b) => (/-alpha/i.test(a.filename) ? 0 : 1) - (/-alpha/i.test(b.filename) ? 0 : 1));
      if (suspects.length) {
        const mcVer = pack.value?.mc || mc.value;
        const ld = pack.value?.loader || loader.value;
        for (const s of suspects.slice(0, 2)) {
          try {
            await api.uninstallContent(inst.id, "mod", s.filename);
            const res = await api.projectVersions(s.platform, s.id, mcVer, ld, 0, false);
            const v = pickCompatibleVersion(res.versions || [], ld);
            if (v) {
              await api.installContent(inst.id, s.platform, s.id, v.id, "mod");
              fixLog.value.push(`JPMS 冲突：已把测试版 ${s.name} 换成正式版 ${v.version_number || v.id}`);
            } else {
              fixLog.value.push(`JPMS 冲突：已移除测试版 ${s.name}，未找到可替换的正式版`);
            }
          } catch (e) {
            fixLog.value.push(`JPMS 冲突：处理 ${s.name} 失败 ${String(e).slice(0, 60)}`);
          }
        }
        return true;
      }
      fixLog.value.push("JPMS 冲突：已识别但未找到可安全替换的测试版模组，未做改动");
      return false;
    }

    const fix = await invoke<WishFixResult>("wish_fix", {
      prompt: prompt.value,
      mc: pack.value?.mc || mc.value,
      loader: pack.value?.loader || loader.value,
      crash: {
        title: diag?.title || "启动崩溃",
        causes: (diag?.causes || []).map((c: any) => c.title),
        affected_mods: diag?.affected_mods || [],
        log_tail: [
          extractErrorExcerpt(diagTail),
          diag ? JSON.stringify(diag).slice(0, 2500) : "",
          diagTail.slice(-3000),
        ].filter(Boolean).join("\n").slice(0, 12000),
      },
      installed: installed.map(({ filename, ...rest }) => rest),
      session_id: ensureWishSession(),
    });
    const strategy = fix.strategy || "none";
    fixLog.value.push(`分析（${strategy}）：${fix.explanation || "无说明"}`);

    // 缺前置：自动装上并重启验证；绝不删模组，避免把整合包删空
    if (strategy === "add_dependencies" || strategy === "none") {
      if (fix.add?.length) {
        fixLog.value.push(`AI 建议补充前置：${fix.add.join("、")}`);
        const n = await installMissingDeps(inst, fix.add, pack.value?.mc || mc.value, pack.value?.loader || loader.value);
        if (n > 0) {
          fixLog.value.push(`已自动补装 ${n} 个前置，准备重新启动验证`);
          return true;
        }
        // 一个都没补上：说明这些前置在该版本/加载器下根本不存在，再补也没用。
        // 这时删掉依赖它们的模组，否则会一直崩在同一行。
        fixLog.value.push("前置自动安装失败，改为移除依赖它的模组");
        const removed = await removeDependentsOfMissingDeps(inst, diagTail, fix.add);
        if (removed > 0) {
          fixLog.value.push(`已移除 ${removed} 个依赖缺失前置的模组，准备重新启动验证`);
          return true;
        }
        fixLog.value.push("也没找到依赖该前置的模组，请手动排查");
      } else {
        fixLog.value.push("未执行任何删除，请查看右侧对话或日志");
      }
      return false;
    }

    const remaining = Math.max(0, 3 - removedTotal.value);
    if (remaining === 0) {
      fixLog.value.push("已累计删除 3 个模组仍未解决，停止自动删除，请手动排查");
      return false;
    }
    const perRound = strategy === "remove_conflict" ? 1 : 5;
    let removed = 0;
    for (const r of fix.remove.slice(0, Math.min(perRound, remaining))) {
      if (r.required) {
        fixLog.value.push(`跳过必含模组：${r.name}`);
        continue;
      }
      const hit = installed.find((i) => i.platform === r.platform && i.id === r.id);
      if (hit) {
        await api.uninstallContent(inst.id, "mod", hit.filename);
        removed += 1;
        fixLog.value.push(`移除：${hit.name}`);
      }
    }
    removedTotal.value += removed;
    if (fix.add?.length) {
      await installMissingDeps(inst, fix.add, pack.value?.mc || mc.value, pack.value?.loader || loader.value);
    }
    if (!removed) fixLog.value.push("没有可安全移除的模组，停止自动修复");
    return removed > 0;
  } catch (e) {
    fixLog.value.push(`修复失败：${String(e).slice(0, 140)}`);
    return false;
  }
}

async function verifyAndFix(inst: { id: string }, append = false) {
  verifying.value = true;
  suppressCrashDialog.value = true;
  currentInst.value = inst;
  if (!append) {
    fixLog.value = [];
    removedTotal.value = 0;
  }
  void saveHistory();
  try {
    const MAX_ROUNDS = 3;
    for (let round = 1; round <= MAX_ROUNDS; round++) {
      phase.value = `第 ${round} 次启动检查`;
      fixLog.value.push(`▶ 第 ${round} 次启动，等待最多 90 秒…`);
      const crash = await launchAndWatch(inst.id);
      if (!crash) {
        phase.value = "启动正常";
        fixLog.value.push("✓ 游戏已正常启动，自动检查结束");
        return;
      }
      fixLog.value.push(`✗ ${crash.label}`);
      let detail = crash.detail || "";
      // 只有退出码、没有崩溃事件时，主动从启动日志里捞错误行
      if (!detail) {
        try {
          const raw = await invoke<string>("read_launch_log", { instanceId: inst.id });
          detail = extractErrorExcerpt(raw);
        } catch {}
      }
      if (detail) {
        // 缩进展示原始错误，用户不用去翻日志也能看到到底崩在哪
        for (const line of detail.split(/\r?\n/).filter(Boolean).slice(0, 20)) {
          fixLog.value.push(`    ${line.slice(0, 300)}`);
        }
      } else {
        fixLog.value.push("    （未捕获到具体错误，请到实例详情页查看日志）");
      }
      if (round === MAX_ROUNDS) {
        fixLog.value.push(`已自动修复 ${MAX_ROUNDS} 轮仍异常，停止以免反复消耗资源。可以在右侧对话里问 AI，或点「继续修改」调整清单`);
        return;
      }
      if (!(await applyFix(inst))) return;
      fixLog.value.push("修复完成，准备重新启动…");
    }
  } finally {
    verifying.value = false;
    suppressCrashDialog.value = false;
    phase.value = "";
    void saveHistory();
  }
}

async function install() {
  if (!pack.value) return;
  const list = pack.value.mods.filter((m) => chosen.value.has(modKey(m)));
  if (!list.length) return;
  installing.value = true;
  cancelled.value = false;
  failed.value = [];
  fixLog.value = [];
  const targetMc = pack.value.mc || mc.value;
  const targetLoader = pack.value.loader || loader.value;
  progress.value = { done: 0, total: list.length, text: "创建实例…" };
  let inst: any = null;
  try {
    const name = (pack.value.name || "定制整合包").slice(0, 40);
    inst = await api.createInstance(name, targetMc, targetLoader, null);
    currentInst.value = { id: inst.id };
    // 按清单体量分配内存：新建实例的默认值装二十多个模组会直接 OOM，
    // 表现就是"什么都没干就崩了"。上限 8G，避免低配机把系统内存吃光。
    const ramMB = Math.min(8192, Math.max(2048, (pack.value.estimated?.ram_gb || 4) * 1024));
    try {
      await api.updateInstance({ id: inst.id, max_memory_mb: ramMB });
      fixLog.value.push(`已分配内存 ${ramMB} MB`);
    } catch {}
    progress.value = { done: 0, total: list.length, text: "安装游戏本体…" };
    try {
      await api.installGame(inst.id);
    } catch (e) {
      failed.value.push(`游戏本体：${String(e).slice(0, 90)}`);
    }
    if (cancelled.value) {
      progress.value.text = "已取消，游戏本体已处理，跳过模组安装";
      return;
    }
    // 客户端按需补依赖：服务端 mod_deps 表只覆盖热门模组，长尾模组的必需前置
    // 在这里按当前 mc/loader 现查现补，追加到安装队列（不挤占 25 个主题名额）。
    progress.value = { done: 0, total: list.length, text: "检查必需前置…" };
    try {
      const known = new Set(list.map(modKey));
      const extra: WishMod[] = [];
      for (const m of [...list]) {
        if (m.platform !== "modrinth" || cancelled.value) continue;
        try {
          const res = await api.projectVersions(m.platform, m.id, targetMc, targetLoader, 0, false);
          const v = pickCompatibleVersion(res.versions || [], targetLoader);
          if (!v) continue;
          const deps = await api.projectDependencies(m.platform, m.id, v.id);
          for (const d of deps) {
            if (d.dependencyType !== "required" || !d.slug) continue;
            if (!depLoaderSafe(d.slug, targetLoader)) continue;
            const key = `modrinth:${d.slug}`;
            if (known.has(key)) continue;
            known.add(key);
            extra.push({
              platform: "modrinth", id: d.slug, name_en: d.title || d.slug,
              required: true, reason: `「${m.name_zh || m.name_en || m.id}」的必需前置`,
            });
          }
        } catch {
          // 单个模组查依赖失败不影响整体安装，装完由 verifyAndFix 兜底
        }
      }
      list.push(...extra);
    } catch (e) {
      failed.value.push(`依赖检查：${String(e).slice(0, 90)}`);
    }
    if (cancelled.value) {
      progress.value.text = "已取消";
      return;
    }

    // 版本查询与安装都是独立的：后端 add_content 有实例元数据锁，下载任务各带
    // taskId，可以并行。限制 4 路，避免一次几十个请求把镜像站打爆。
    const CONCURRENCY = 4;
    let cursor = 0;
    let done = 0;
    const worker = async () => {
      while (!cancelled.value) {
        const i = cursor++;
        if (i >= list.length) return;
        const m = list[i];
        const label = m.name_zh || m.name_en || m.id;
        progress.value = { done, total: list.length, text: `安装 ${done + 1}/${list.length}：${label}` };
        try {
          const res = await api.projectVersions(m.platform, m.id, targetMc, targetLoader, 0, false);
          const all: any[] = res.versions || [];
          const v = pickCompatibleVersion(all, targetLoader);
          if (!v) {
            failed.value.push(`${label}：没有适配 ${targetMc} / ${targetLoader} 的版本（${all.length} 个候选均不匹配）`);
          } else {
            await api.installContent(inst.id, m.platform, m.id, v.id, "mod");
          }
        } catch (e) {
          failed.value.push(`${label}：${String(e).slice(0, 90)}`);
        }
        done += 1;
        progress.value = { done, total: list.length, text: `已处理 ${done}/${list.length}` };
      }
    };
    await Promise.all(
      Array.from({ length: Math.min(CONCURRENCY, list.length) }, () => worker()),
    );
    progress.value.text = cancelled.value
      ? `已取消，已安装 ${progress.value.done}/${list.length}`
      : failed.value.length
        ? `完成，${failed.value.length} 个失败`
        : "全部安装完成";

    // 装完读回每个 jar 的 mods.toml 做版本体检：核心与附属版本对不上时，
    // 直接崩在 mixin / NoSuchMethod 阶段，看日志也难判断是谁的问题。
    if (!cancelled.value) {
      progress.value = { done: list.length, total: list.length, text: "检查模组版本兼容…" };
      try {
        const alignLog = await alignModVersions(inst.id, targetMc, targetLoader, list);
        if (alignLog.length) fixLog.value.push(...alignLog);
      } catch (e) {
        fixLog.value.push(`版本体检失败：${String(e).slice(0, 90)}`);
      }
    }
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    installing.value = false;
    void saveHistory();
    if (!cancelled.value && inst?.id) {
      // 本地模式不自动修复：崩溃诊断要请求服务端，与「只用本机」冲突
      if (autoFix.value && !ownModel.value) {
        // append=true：保留安装阶段写下的内存分配、版本对齐记录
        void verifyAndFix(inst, true);
      } else {
        router.push({ name: "instance", params: { id: String(inst.id) } });
      }
    }
  }
}

function cancelInstallFlow() {
  if (!installing.value) return;
  cancelled.value = true;
  progress.value.text = "正在取消…";
  // 卡在 installGame 下载时只设标志没用，必须通知后端取消当前实例的安装任务
  if (currentInst.value?.id) {
    api.cancelInstall(currentInst.value.id).catch(() => {});
  }
}

function openInstance() {
  if (!currentInst.value) return;
  router.push({ name: "instance", params: { id: String(currentInst.value.id) } });
}
</script>

<template>
  <div class="qx-page wish-page">
    <div class="wish-layout" :class="{ collapsed: layoutCollapsed }">
      <div class="wish-main">
        <header class="wish-head">
          <div class="wish-head-row">
            <h1>定制整合包</h1>
            <div class="head-actions">
              <NButton size="small" @click="resetWorkspace">新建</NButton>
              <NButton size="small" @click="historyOpen = true">历史（{{ historyItems.length }}）</NButton>
            </div>
          </div>
        </header>

        <section class="wish-form glass">
          <p class="wish-form-hint">
            描述想和谁玩、要什么玩法、电脑配置如何，服务端会按玩法编排一份可安装清单。
            <strong>需要登录 QookiX 账号</strong>。{{ quotaText }}
          </p>
          <NInput
            v-model:value="prompt"
            type="textarea"
            :rows="3"
            placeholder="例如：想和两个朋友联机，要有机械动力和魔法类，电脑配置一般，别太大"
            @keydown.ctrl.enter="generate()"
          />
          <div class="wish-row">
            <label class="wish-field">
              <span>版本</span>
              <NSelect v-model:value="mc" :options="versionOptions" filterable style="width: 140px" />
            </label>
            <label class="wish-field">
              <span>加载器</span>
              <NSelect v-model:value="loader" :options="loaderOptions" style="width: 130px" />
            </label>
            <NButton type="primary" :loading="loading" :disabled="loading || !prompt.trim()" @click="generate()">
              {{ loading ? "生成中…" : "生成清单" }}
            </NButton>
          </div>
          <div class="wish-own-model">
            <NCheckbox v-model:checked="ownModel" :disabled="!llmReady">使用自定义 API 生成</NCheckbox>
            <span class="own-model-tip">
              <template v-if="llmReady">
                复用
                <button type="button" class="tip-link" @click="openTranslateSettings">翻译与 AI 模型 → 自定义 API</button>
                ：{{ llmLabel }}
              </template>
              <template v-else>
                要用自定义 API 生成，先去
                <button type="button" class="tip-link" @click="openTranslateSettings">设置 → 翻译与 AI 模型</button>
                把服务切成「自定义 API（OpenAI 兼容）」，填好地址、Key 和模型再回来
              </template>
            </span>
          </div>
          <p v-if="errorMsg" class="wish-error">{{ errorMsg }}</p>
        </section>

        <section v-if="pack" class="wish-result glass">
          <div class="wish-result-head">
            <h2>{{ pack.name }}</h2>
            <span class="hint">
              {{ pack.mods.length }} 个模组 · 预计 {{ pack.estimated?.ram_gb || "-" }}GB 内存 ·
              {{ pack.estimated?.download_mb || "-" }}MB 下载
            </span>
          </div>
          <p v-if="pack.keywords?.length" class="hint">检索词：{{ pack.keywords.join(" / ") }}</p>

          <div class="wish-groups">
            <div v-for="g in modGroups" :key="g.key" class="wish-group">
              <p class="wish-group-head">{{ g.label }}（{{ g.mods.length }}）</p>
              <ul class="wish-list">
                <li v-for="m in g.mods" :key="modKey(m)" :class="{ dim: !chosen.has(modKey(m)) }">
                  <div class="wish-mod-row">
                    <NCheckbox :checked="chosen.has(modKey(m))" @update:checked="toggle(m)" />
                    <span class="wish-name" :title="m.name_zh || m.name_en">{{ displayName(m) }}</span>
                    <span class="wish-reason">{{ m.reason }}</span>
                  </div>
                </li>
              </ul>
            </div>
          </div>

          <div v-if="pack.warnings?.length" class="wish-warn">
            <p v-for="w in pack.warnings" :key="w">⚠ {{ w }}</p>
          </div>

          <div class="wish-actions">
            <NButton
              type="primary"
              :disabled="installing || verifying || chosen.size === 0"
              @click="install"
            >
              {{ installing ? progress.text : `创建实例并安装（${chosen.size}）` }}
            </NButton>
            <NButton v-if="installing" @click="cancelInstallFlow">取消安装</NButton>
            <span v-if="installing" class="hint">{{ progress.done }}/{{ progress.total }}</span>
          </div>

          <div class="wish-refine">
            <NInput
              v-model:value="refineInput"
              :placeholder="ownModel ? '本地模式下不支持多轮修改' : '继续提要求，例如：再加个地图模组，把魔法类去掉'"
              :disabled="ownModel || refining || installing || verifying"
              @keydown.enter="refine"
            />
            <NButton
              :loading="refining"
              :disabled="ownModel || refining || !refineInput.trim() || installing || verifying"
              @click="refine"
            >
              {{ refining ? "修改中…" : "继续修改" }}
            </NButton>
          </div>
          <p v-if="refineReply" class="wish-refine-reply">{{ refineReply }}</p>

          <div class="wish-autofix">
            <NCheckbox v-model:checked="autoFix" :disabled="ownModel || installing || verifying" />
            <span>
              {{ ownModel
                ? "本地模式下不做自动修复：崩溃诊断需要请求服务端，与「只用本机」冲突"
                : "装完自动启动并检查崩溃，失败时由 AI 删/补模组后重启（会上传脱敏后的崩溃日志摘要）" }}
            </span>
          </div>

          <div v-if="fixLog.length" class="wish-verify">
            <div class="wish-verify-head">
              <strong>{{ phase || "自动检查记录" }}</strong>
              <div class="wish-verify-actions">
                <NButton
                  size="small"
                  :disabled="verifying || !currentInst?.id"
                  @click="fixLog.push('—— 继续自动修复 ——'); verifyAndFix(currentInst!, true)"
                >继续自动修复</NButton>
                <NButton size="small" @click="openInstance">打开实例详情</NButton>
              </div>
            </div>
            <p v-for="(line, i) in fixLog" :key="i">{{ line }}</p>
          </div>

          <ul v-if="failed.length" class="wish-fail">
            <li v-for="f in failed" :key="f">✗ {{ f }}</li>
          </ul>
        </section>
      </div>

      <Transition name="chat" @after-leave="layoutCollapsed = true" @before-enter="layoutCollapsed = false">
      <aside v-if="chatOpen" class="wish-chat glass">
        <div class="chat-head">
          <strong>整合包助手</strong>
          <div class="head-actions">
            <NButton
              size="small"
              title="清空当前对话（不会删除历史）"
              :disabled="chatBusy || !chatMessages.length"
              @click="clearChat"
            >清空</NButton>
            <NButton size="small" title="收起对话栏" @click="chatOpen = false">›</NButton>
          </div>
        </div>
        <div class="chat-settings">
          <NCheckbox v-model:checked="clarifyEnabled" :disabled="!!pack || chatBusy">生成前确认需求</NCheckbox>
          <span class="chat-settings-label">最多</span>
          <NInputNumber
            v-model:value="maxClarify"
            :min="1"
            :max="5"
            :disabled="!!pack || chatBusy || !clarifyEnabled"
            size="small"
            style="width: 86px; flex-shrink: 0"
          />
          <span class="chat-settings-label">次</span>
        </div>
        <div class="chat-messages" ref="chatMessagesEl">
          <div v-if="!chatMessages.length" class="chat-empty">
            {{ pack ? "可以问：这个包会爆内存吗？为什么要装这个 mod？启动报错是什么意思？" : "例如：想单人玩个轻松的科技生存，一定要有机械动力（Create），再配点仓储和自动化；不要魔法和光影；16G 旧笔记本，控制在 25 个模组以内。" }}
          </div>
          <div
            v-for="(m, i) in chatMessages"
            :key="i"
            class="chat-msg"
            :class="m.role"
          >
            <span v-if="m.role === 'user'">{{ m.content }}</span>
            <span v-else class="chat-md" v-html="renderChatMarkdown(m.content)" />
          </div>
          <div v-if="chatBusy" class="chat-msg assistant typing">思考中…</div>
          <div v-if="pendingAsk" class="ask-card">
            <strong>{{ pendingAsk.question }}</strong>
            <div class="ask-options">
              <NButton
                v-for="(opt, i) in pendingAsk.options"
                :key="i"
                size="small"
                :disabled="chatBusy"
                @click="answerClarify(opt)"
              >{{ opt }}</NButton>
              <NButton size="small" :disabled="chatBusy" @click="answerClarify('按默认继续')">按默认继续</NButton>
            </div>
            <span v-if="pendingAsk.allow_free" class="ask-hint">也可以直接在下面打字回复</span>
          </div>
        </div>
        <div class="chat-input">
          <NInput
            v-model:value="chatInput"
            :placeholder="ownModel ? '本地模式下对话不可用' : (pendingAsk ? '直接回复问题…' : (pack ? '问点什么…' : '描述你想要的整合包…'))"
            :disabled="ownModel || chatBusy"
            @keydown.enter="chatSend()"
          />
          <NButton type="primary" :disabled="ownModel || chatBusy || !chatInput.trim()" @click="chatSend()">
            发送
          </NButton>
        </div>
      </aside>
      </Transition>

      <Transition name="chat-reopen">
        <NButton v-if="!chatOpen" class="chat-reopen" size="small" @click="chatOpen = true">AI 助手 ‹</NButton>
      </Transition>
    </div>

    <NModal
      :show="historyOpen"
      preset="card"
      title="生成历史"
      style="width: min(620px, 88vw)"
      @update:show="historyOpen = $event"
    >
      <div class="history-head">
        <p class="hint" style="margin: 0">保存在本机，点「继续」恢复清单和对话接着改。</p>
        <NButton
          type="error"
          size="small"
          :disabled="!historyItems.length"
          @click="clearAllHistory"
        >{{ clearHistoryArmed ? "再点一次确认" : "清空全部" }}</NButton>
      </div>
      <div class="history-list">
        <div v-if="!historyItems.length" class="history-empty">还没有历史记录。</div>
        <div v-for="h in historyItems" :key="h.id" class="history-item">
          <div class="history-info">
            <strong>{{ h.name }}</strong>
            <span>{{ h.mc }} / {{ h.loader }} · {{ h.pack.mods.length }} 个模组 · {{ h.messages.length }} 条对话</span>
            <span>{{ new Date(h.updated_at * 1000).toLocaleString() }}</span>
          </div>
          <div class="history-btns">
            <NButton size="small" @click="restoreHistory(h)">继续</NButton>
            <NButton size="small" type="error" @click="deleteHistory(h.id)">删除</NButton>
          </div>
        </div>
      </div>
    </NModal>
  </div>
</template>

<style scoped>
/* 内边距和滚动都交给 .content（22px 26px 80px），这里再写一层会让本页比
   其它页面更贴边，看起来不像卡片。 */
.wish-page {
  min-width: 0;
}
.wish-layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 340px;
  gap: var(--gap-page);
  align-items: start;
  transition: grid-template-columns var(--dur-md) var(--ease-out);
}
.wish-layout.collapsed {
  grid-template-columns: minmax(0, 1fr);
}
.wish-main {
  display: flex;
  flex-direction: column;
  gap: var(--gap-page);
  min-width: 0;
}
.wish-head-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}
.head-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.wish-head h1 {
  font-size: 20px;
  font-weight: 650;
  margin: 0;
}
/* 与实例卡 / 服务器卡 / 项目卡同一套：只靠 --panel 明度差 + --card-shadow
   定义边界，不加描边，也不做悬停高亮。 */
.wish-form,
.wish-result {
  border-radius: var(--r-lg);
  padding: 16px 18px;
  box-shadow: var(--card-shadow);
}
.wish-own-model {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 12px;
  flex-wrap: wrap;
}
.own-model-tip {
  font-size: 11px;
  line-height: 1.5;
  opacity: 0.6;
  flex: 1;
  min-width: 200px;
}
/* 说明里的跳转入口：做成看起来像链接的行内按钮，不抢勾选框的视觉重量 */
.tip-link {
  background: none;
  border: 0;
  padding: 0;
  font: inherit;
  color: var(--accent);
  cursor: pointer;
  text-decoration: underline;
  text-underline-offset: 2px;
}
.tip-link:hover {
  opacity: 0.85;
}

.wish-form-hint {
  margin: 0 0 12px;
  font-size: 12px;
  line-height: 1.6;
  opacity: 0.72;
}
.wish-form-hint strong {
  font-weight: 600;
  opacity: 0.9;
}
.wish-form textarea {
  width: 100%;
  resize: vertical;
  border-radius: 10px;
  padding: 10px 12px;
  font: inherit;
  line-height: 1.6;
  border: 1px solid rgba(128, 128, 128, 0.35);
  background: rgba(0, 0, 0, 0.12);
  color: inherit;
}
.wish-row {
  display: flex;
  gap: 10px;
  align-items: flex-end;
  margin-top: 10px;
  flex-wrap: wrap;
}
.wish-field {
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 12px;
  opacity: 0.85;
}
.wish-field select {
  padding: 6px 10px;
  border-radius: 8px;
  border: 1px solid rgba(128, 128, 128, 0.35);
  background: rgba(0, 0, 0, 0.12);
  color: inherit;
}
.wish-result-head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  flex-wrap: wrap;
}
.wish-result-head h2 {
  font-size: 16px;
  margin: 0;
}
.wish-groups {
  margin-top: 10px;
  max-height: 46vh;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.wish-group-head {
  margin: 0 0 2px;
  font-size: 12px;
  font-weight: 600;
  opacity: 0.62;
  letter-spacing: 0.02em;
}
.wish-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.wish-list li {
  border-radius: 8px;
  padding: 2px 4px;
}
.wish-list li:hover {
  background: rgba(128, 128, 128, 0.12);
}
.wish-mod-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  cursor: pointer;
}
.wish-name {
  font-weight: 550;
}
.wish-meta {
  font-size: 11px;
  opacity: 0.65;
}
.wish-reason {
  margin-left: auto;
  font-size: 11px;
  opacity: 0.55;
}
.wish-list li.dim {
  opacity: 0.42;
}
.wish-warn {
  margin-top: 10px;
  font-size: 12px;
  opacity: 0.8;
}
.wish-warn p {
  margin: 2px 0;
}
.wish-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-top: 12px;
}
.wish-refine {
  display: flex;
  gap: 8px;
  margin-top: 10px;
}
.wish-refine input {
  flex: 1;
  min-width: 0;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid rgba(128, 128, 128, 0.35);
  background: rgba(0, 0, 0, 0.12);
  color: inherit;
  font: inherit;
  font-size: 12px;
}
.wish-refine-reply {
  margin: 6px 0 0;
  font-size: 12px;
  opacity: 0.8;
}
.wish-autofix {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 10px;
  font-size: 12px;
  opacity: 0.85;
  cursor: pointer;
}
.wish-verify {
  margin-top: 10px;
  border-radius: 10px;
  padding: 10px 12px;
  background: rgba(128, 128, 128, 0.1);
  font-size: 12px;
}
.wish-verify-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  margin-bottom: 6px;
}
.wish-verify-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.wish-verify p {
  margin: 3px 0;
  line-height: 1.5;
}
.wish-fail {
  margin: 10px 0 0;
  padding-left: 18px;
  font-size: 12px;
  opacity: 0.8;
}
.wish-error {
  margin: 8px 0 0;
  color: #f56c6c;
  font-size: 12px;
}

/* 右侧对话栏 */
.chat-enter-active,
.chat-leave-active {
  transition: opacity var(--dur-md) var(--ease-out), transform var(--dur-md) var(--ease-out);
}
.chat-enter-from,
.chat-leave-to {
  opacity: 0;
  transform: translateX(14px);
}
.chat-reopen-enter-active,
.chat-reopen-leave-active {
  transition: opacity var(--dur-md) var(--ease-out), transform var(--dur-md) var(--ease-out);
}
.chat-reopen-enter-from,
.chat-reopen-leave-to {
  opacity: 0;
  transform: translateX(10px);
}
.wish-chat {
  position: sticky;
  top: 8px;
  height: calc(100vh - 150px);
  min-height: 360px;
  border-radius: var(--r-lg);
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  box-shadow: var(--card-shadow);
}
.chat-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.chat-head strong {
  font-size: 14px;
}
.chat-settings {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 11px;
  opacity: 0.85;
}
.chat-settings-label {
  opacity: 0.7;
  white-space: nowrap;
}
.ask-card {
  align-self: stretch;
  display: flex;
  flex-direction: column;
  gap: 8px;
  border-radius: var(--r-md);
  padding: 10px;
  background: var(--accent-08);
  font-size: 12px;
}
.ask-options {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.ask-hint {
  opacity: 0.65;
}
.chat-messages {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 2px;
}
.chat-empty {
  font-size: 12px;
  opacity: 0.55;
  line-height: 1.6;
  padding: 8px 4px;
}
.chat-msg {
  max-width: 94%;
  border-radius: 10px;
  padding: 7px 10px;
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-word;
}
.chat-msg.user {
  align-self: flex-end;
  background: var(--accent-20);
}
.chat-msg.assistant {
  align-self: flex-start;
  background: var(--w-10);
  transition: background var(--dur-md) var(--ease-out);
}
.chat-msg.typing {
  opacity: 0.6;
}
.chat-md {
  white-space: normal;
}
.chat-md :deep(p) { margin: 0 0 6px; }
.chat-md :deep(p:last-child) { margin-bottom: 0; }
.chat-md :deep(ul),
.chat-md :deep(ol) { margin: 4px 0 6px; padding-left: 18px; }
.chat-md :deep(li) { margin: 2px 0; }
.chat-md :deep(strong) { font-weight: 600; }
.chat-md :deep(code) {
  background: var(--w-10);
  border-radius: 3px;
  padding: 1px 4px;
  font-size: 11px;
}
.chat-md :deep(pre) {
  background: var(--w-10);
  border-radius: 6px;
  padding: 6px 8px;
  overflow-x: auto;
  margin: 6px 0;
}
.chat-md :deep(a) { color: var(--accent); text-decoration: underline; }
.chat-input {
  display: flex;
  gap: 6px;
}
.chat-input input {
  flex: 1;
  min-width: 0;
  padding: 7px 9px;
  border-radius: 8px;
  border: 1px solid rgba(128, 128, 128, 0.35);
  background: rgba(0, 0, 0, 0.12);
  color: inherit;
  font: inherit;
  font-size: 12px;
}
.chat-reopen {
  position: fixed;
  right: 16px;
  top: 62px;
  z-index: 20;
  border-radius: 18px;
  padding: 6px 12px;
  border: 1px solid rgba(128, 128, 128, 0.4);
  background: rgba(24, 24, 24, 0.85);
  color: inherit;
  cursor: pointer;
  font-size: 12px;
}

/* 历史记录 */
.history-mask {
  position: fixed;
  inset: 0;
  z-index: 80;
  display: flex;
  align-items: center;
  justify-content: center;
  background: rgba(0, 0, 0, 0.55);
}
.history-panel {
  width: min(620px, 88vw);
  max-height: 76vh;
  border-radius: 16px;
  padding: 16px 18px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.history-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.history-head strong {
  font-size: 15px;
}
.history-list {
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.history-empty {
  font-size: 12px;
  opacity: 0.6;
  padding: 16px 0;
  text-align: center;
}
.history-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  border-radius: 10px;
  padding: 9px 11px;
  background: rgba(128, 128, 128, 0.1);
}
.history-info {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  font-size: 12px;
}
.history-info span {
  opacity: 0.65;
}
.history-btns {
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}

@media (max-width: 1150px) {
  .wish-layout,
  .wish-layout.collapsed {
    grid-template-columns: minmax(0, 1fr);
  }
  .wish-chat {
    position: fixed;
    right: 12px;
    top: 52px;
    bottom: 74px;
    width: min(360px, 82vw);
    height: auto;
    z-index: 40;
    box-shadow: 0 12px 40px rgba(0, 0, 0, 0.45);
  }
}
</style>
