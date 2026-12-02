<script setup lang="ts">
import { computed, ref, watch, onMounted, onUnmounted } from "vue";
import { useRouter, useRoute } from "vue-router";
import { NButton, NCheckbox, NInput, NInputNumber, NModal, NSelect } from "naive-ui";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { api } from "../api";

interface WishMod {
  platform: string;
  id: string;
  name_zh?: string;
  name_en?: string;
  downloads?: number;
  reason?: string;
  required?: boolean;
  deps?: string[];
}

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
    if (typeof s.chatOpen === "boolean") chatOpen.value = s.chatOpen;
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

onUnmounted(() => {
  unlisteners.forEach((fn) => fn());
  unlisteners = [];
});

const modKey = (m: WishMod) => `${m.platform}:${m.id}`;

function fmtDownloads(n?: number) {
  if (!n) return "0";
  if (n >= 1e8) return (n / 1e8).toFixed(1) + " 亿";
  if (n >= 1e4) return (n / 1e4).toFixed(0) + " 万";
  return String(n);
}

function toggle(m: WishMod) {
  const key = modKey(m);
  const next = new Set(chosen.value);
  next.has(key) ? next.delete(key) : next.add(key);
  chosen.value = next;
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
    const p = await invoke<WishPack>("wish_generate", {
      prompt: prompt.value,
      mc: mc.value,
      loader: loader.value,
    });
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
  }
}

async function refine() {
  if (!pack.value || !refineInput.value.trim()) return;
  refining.value = true;
  errorMsg.value = "";
  const instruction = refineInput.value.trim();
  const previous = new Set(pack.value.mods.map(modKey));
  const wasChosen = new Set(chosen.value);
  try {
    const res = await invoke<{ pack: WishPack; reply: string }>("wish_refine", {
      prompt: prompt.value,
      instruction,
      pack: pack.value,
    });
    pack.value = res.pack;
    // 保留的模组沿用原来的勾选状态，新补的默认勾选
    chosen.value = new Set(
      res.pack.mods.filter((m) => {
        const key = modKey(m);
        return !previous.has(key) || wasChosen.has(key);
      }).map(modKey),
    );
    refineReply.value = res.reply;
    refineInput.value = "";
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    refining.value = false;
    void saveHistory();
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
    if (!pack.value) {
      prompt.value = question;
      clarifyNotes.value = [];
      askedClarify.value = 0;
      await runClarifyOrGenerate();
    } else {
      const history = chatMessages.value.slice(0, -1).slice(-6).map((m) => ({ role: m.role, content: m.content }));
      const answer = await invoke<string>("wish_chat", {
        question,
        pack: pack.value,
        crashSummary: fixLog.value.join("\n"),
        history,
      });
      chatMessages.value.push({ role: "assistant", content: answer });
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
  fixLog.value = [];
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
  saveSession();
  if (route.query.history) router.replace({ path: "/toolbox/wish" });
}

// 启动后监听退出/崩溃事件；90 秒内没退出就算启动成功，正常游玩不干预。
function launchAndWatch(id: string): Promise<{ label: string } | null> {
  return new Promise((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let cleanup = () => {};
    const finish = (value: { label: string } | null) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(value);
    };
    (async () => {
      const unExit = await listen<any>("launch://exit", (e) => {
        if (e.payload?.instanceId !== id) return;
        const code = e.payload.code;
        finish(code === 0 ? null : { label: `游戏非正常退出（退出码 ${code}）` });
      });
      const unCrash = await listen<any>("launch://crash", (e) => {
        if (e.payload?.instanceId !== id) return;
        finish({ label: e.payload?.title || "检测到崩溃" });
      });
      unlisteners.push(unExit, unCrash);
      cleanup = () => {
        unExit();
        unCrash();
        if (timer) clearTimeout(timer);
        unlisteners = unlisteners.filter((fn) => fn !== unExit && fn !== unCrash);
      };
      timer = setTimeout(() => finish(null), 90_000);
      try {
        await api.launchInstance(id);
      } catch (e) {
        finish({ label: `启动失败：${String(e).slice(0, 100)}` });
      }
    })();
  });
}

function extractErrorExcerpt(log: string): string {
  const hits = log.split(/\r?\n/).filter((line) =>
    /ERROR|Exception|Caused by|Requested by|Actual version|Mod ID|Missing|duplicate|reads more than one/i.test(line),
  );
  return hits.slice(-70).join("\n").slice(0, 7000);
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
    });
    const strategy = fix.strategy || "none";
    fixLog.value.push(`分析（${strategy}）：${fix.explanation || "无说明"}`);

    // 缺前置 / 原因不明：绝不删模组，避免把整合包删空
    if (strategy === "add_dependencies" || strategy === "none") {
      if (fix.add?.length) fixLog.value.push(`需要补充前置：${fix.add.join("、")}（请手动安装）`);
      else fixLog.value.push("未执行任何删除，请查看右侧对话或日志");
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
    if (fix.add?.length) fixLog.value.push(`建议补充：${fix.add.join("、")}（需手动安装）`);
    if (!removed) fixLog.value.push("没有可安全移除的模组，停止自动修复");
    return removed > 0;
  } catch (e) {
    fixLog.value.push(`修复失败：${String(e).slice(0, 140)}`);
    return false;
  }
}

async function verifyAndFix(inst: { id: string }) {
  verifying.value = true;
  currentInst.value = inst;
  fixLog.value = [];
  removedTotal.value = 0;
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
      if (round === MAX_ROUNDS) {
        fixLog.value.push(`已自动修复 ${MAX_ROUNDS} 轮仍异常，停止以免反复消耗资源。可以在右侧对话里问 AI，或点「继续修改」调整清单`);
        return;
      }
      if (!(await applyFix(inst))) return;
      fixLog.value.push("修复完成，准备重新启动…");
    }
  } finally {
    verifying.value = false;
    phase.value = "";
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
    const name = (pack.value.name || "许愿整合包").slice(0, 40);
    inst = await api.createInstance(name, targetMc, targetLoader, null);
    currentInst.value = { id: inst.id };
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
          const want = targetLoader.toLowerCase();
          // 不能用 versions[0]：镜像/官方返回的顺序不保证按 loader 排，
          // 装错平台的 mod 会在启动时报一堆 fabric_api_* MISSING。
          const v = all.find((x) => (x.loaders || []).some((l: string) => l.toLowerCase() === want))
            || all.find((x) => !(x.loaders || []).length);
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
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    installing.value = false;
    void saveHistory();
    if (!cancelled.value && inst?.id) {
      if (autoFix.value) {
        void verifyAndFix(inst);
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
    <div class="wish-layout" :class="{ collapsed: !chatOpen }">
      <div class="wish-main">
        <header class="wish-head">
          <div class="wish-head-row">
            <h1>许愿整合包</h1>
            <div class="head-actions">
              <NButton size="small" @click="resetWorkspace">新建</NButton>
              <NButton size="small" @click="historyOpen = true">历史（{{ historyItems.length }}）</NButton>
            </div>
          </div>
          <p class="hint">
            描述想和谁玩、要什么玩法、电脑配置如何，服务端会检索并补全前置，给出一份可安装清单。
            <strong>需要登录 QookiX 账号</strong>，每个自然日限生成 1 个整合包。
          </p>
        </header>

        <section class="wish-form glass">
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

          <ul class="wish-list">
            <li v-for="m in pack.mods" :key="modKey(m)" :class="{ dim: !chosen.has(modKey(m)) }">
              <div class="wish-mod-row">
                <NCheckbox :checked="chosen.has(modKey(m))" @update:checked="toggle(m)" />
                <span class="wish-name">{{ m.name_zh || m.name_en }}</span>
                <span class="wish-meta">{{ m.platform }} · {{ fmtDownloads(m.downloads) }}</span>
                <span class="wish-reason">{{ m.reason }}</span>
              </div>
            </li>
          </ul>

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
              placeholder="继续提要求，例如：再加个地图模组，把魔法类去掉"
              :disabled="refining || installing || verifying"
              @keydown.enter="refine"
            />
            <NButton
              :loading="refining"
              :disabled="refining || !refineInput.trim() || installing || verifying"
              @click="refine"
            >
              {{ refining ? "修改中…" : "继续修改" }}
            </NButton>
          </div>
          <p v-if="refineReply" class="wish-refine-reply">{{ refineReply }}</p>

          <div class="wish-autofix">
            <NCheckbox v-model:checked="autoFix" :disabled="installing || verifying" />
            <span>装完自动启动并检查崩溃，失败时由 AI 删/补模组后重启（会上传脱敏后的崩溃日志摘要）</span>
          </div>

          <div v-if="fixLog.length" class="wish-verify">
            <div class="wish-verify-head">
              <strong>{{ phase || "自动检查记录" }}</strong>
              <NButton size="small" @click="openInstance">打开实例详情</NButton>
            </div>
            <p v-for="(line, i) in fixLog" :key="i">{{ line }}</p>
          </div>

          <ul v-if="failed.length" class="wish-fail">
            <li v-for="f in failed" :key="f">✗ {{ f }}</li>
          </ul>
        </section>
      </div>

      <Transition name="chat">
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
        <p class="chat-hint">
          {{ pack ? `已带入当前清单${fixLog.length ? "与启动记录" : ""}，只回答不改动` : "直接描述你想要的整合包，我会检索并在这里回显执行轨迹" }}
        </p>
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
        <div class="chat-messages">
          <div v-if="!chatMessages.length" class="chat-empty">
            {{ pack ? "可以问：这个包会爆内存吗？为什么要装这个 mod？启动报错是什么意思？" : "例如：想单人玩个轻松的科技生存，一定要有机械动力（Create），再配点仓储和自动化；不要魔法和光影；16G 旧笔记本，控制在 25 个模组以内。" }}
          </div>
          <div
            v-for="(m, i) in chatMessages"
            :key="i"
            class="chat-msg"
            :class="m.role"
          >{{ m.content }}</div>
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
            :placeholder="pendingAsk ? '直接回复问题…' : (pack ? '问点什么…' : '描述你想要的整合包…')"
            :disabled="chatBusy"
            @keydown.enter="chatSend()"
          />
          <NButton type="primary" :disabled="chatBusy || !chatInput.trim()" @click="chatSend()">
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
.wish-page {
  padding: 18px 20px 32px;
  overflow-y: auto;
}
.wish-layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 340px;
  gap: 14px;
  align-items: start;
}
.wish-layout.collapsed {
  grid-template-columns: minmax(0, 1fr);
}
.wish-main {
  display: flex;
  flex-direction: column;
  gap: 14px;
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
  margin: 0 0 4px;
}
.wish-form,
.wish-result {
  border-radius: var(--r-lg);
  padding: 14px 16px;
  transition: box-shadow var(--dur-md) var(--ease-out);
}
.wish-form:hover,
.wish-result:hover {
  box-shadow: var(--card-shadow-hover);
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
.wish-list {
  list-style: none;
  margin: 10px 0 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
  max-height: 46vh;
  overflow-y: auto;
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
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.chat-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.chat-head strong {
  font-size: 14px;
}
.chat-hint {
  margin: 0;
  font-size: 11px;
  opacity: 0.65;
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
