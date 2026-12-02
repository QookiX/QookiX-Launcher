<script setup lang="ts">
import { vSegmented } from "../composables/vSegmented";
/**
 * 实例详情页（壳）。
 * 只保留：页头（启动/固定/删除/打开目录）、tab 栏、截图 tab、确认与预览弹窗。
 * 各 tab 的领域逻辑已拆分到 src/components/instance/ 下的子组件：
 *   - ContentTab.vue   内容管理（mods / resourcepacks / shaders）
 *   - SavesTab.vue     世界（单人存档 + 多人服务器）
 *   - SettingsTab.vue  实例设置（Java / 内存 / 别名 / 参数 / 图标）
 *   - FileManager.vue / LogViewer.vue / CrashAnalyzer.vue（早已独立）
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";
import { useInstancesStore } from "../stores/instances";
import { useTasksStore } from "../stores/tasks";
import { useAccountsStore } from "../stores/accounts";
import { usePinsStore, type PinTarget } from "../stores/pins";
import { useMessage, NButton, NModal, NPopover } from "naive-ui";
import { useI18n } from "vue-i18n";
import { api } from "../api";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { getCurrentWebview, type DragDropEvent } from "@tauri-apps/api/webview";
import type { Event } from "@tauri-apps/api/event";
import { useTauriListenerScope } from "../composables/tauriListeners";
import { instanceDetailActive } from "../composables/instanceDetailDrag";
import LogViewer from "../components/LogViewer.vue";
import FileManager from "../components/FileManager.vue";
import CrashAnalyzer from "../components/CrashAnalyzer.vue";
import AppIcon from "../components/AppIcon.vue";
import ExportDialog from "../components/instance/ExportDialog.vue";
import DiagnosticsDialog from "../components/DiagnosticsDialog.vue";
import ContentTab from "../components/instance/ContentTab.vue";
import SavesTab from "../components/instance/SavesTab.vue";
import SettingsTab from "../components/instance/SettingsTab.vue";
import KeybindTab from "../components/instance/KeybindTab.vue";
import { useSlidingIndicator } from "../composables/useSlidingIndicator";
import { fmtDateLocale as fmtDate, fmtSize } from "../utils/format";
import {
  IconBox,
  IconCamera,
  IconCheck,
  IconClock,
  IconDownload,
  IconExternal,
  IconFile,
  IconFolder,
  IconHardDrive,
  IconBug,
  IconImage,
  IconInfo,
  IconKeyboard,
  IconLayers,
  IconLayout,
  IconMapPin,
  IconPlay,
  IconPlus,
  IconRefresh,
  IconSliders,
  IconTrash,
} from "../components/icons";

const route = useRoute();
const router = useRouter();
const instances = useInstancesStore();
const accounts = useAccountsStore();
const message = useMessage();
const { t } = useI18n();
const pins = usePinsStore();

// ---- 确认弹窗（删除实例用）----
const confirmState = ref<{ title: string; content: string; positiveText: string; onOk: () => void | Promise<void> } | null>(null);
const confirmLoading = ref(false);
async function handleConfirm() {
  if (!confirmState.value) return;
  confirmLoading.value = true;
  try {
    await confirmState.value.onOk();
    confirmState.value = null;
  } finally {
    confirmLoading.value = false;
  }
}

const instanceId = route.params.id as string;

// 这个实例如果是从许愿整合包生成的，直接给出回到 AI 工作区的入口
interface WishEntry {
  id: string;
  name: string;
  updated_at: number;
  messages?: { role: string; content: string }[];
  pack: { mods?: unknown[] };
}
const wishEntry = ref<WishEntry | null>(null);
async function loadWishEntry() {
  try {
    const list = await invoke<WishEntry[]>("wish_history_list");
    wishEntry.value = list.find((h) => (h as any).instance_id === instanceId) || null;
  } catch {
    wishEntry.value = null;
  }
}
function continueWishEdit() {
  if (!wishEntry.value) return;
  router.push({ path: "/toolbox/wish", query: { history: wishEntry.value.id } });
}
const _defaultTab = instances.get(instanceId)?.loader === "vanilla" ? "saves" : "mods";
const tab = ref<string>(
  (Array.isArray(route.query.tab) ? route.query.tab[0] : route.query.tab) ?? _defaultTab
);

const instance = computed(() => instances.get(instanceId));

// ---- 文件夹存在性（决定显示哪些 tab）----
const folders = ref<Record<string, boolean>>({});
async function loadFolders() {
  try {
    const r = await api.listInstanceFolders(instanceId);
    folders.value = Object.fromEntries(r.folders.map((f) => [f.name, f.exists]));
  } catch {
    /* ignore */
  }
}

const CONTENT_TABS = ["mods", "shaders", "resourcepacks"];
const KIND_BY_TAB: Record<string, string> = {
  mods: "mod",
  shaders: "shader",
  resourcepacks: "resourcepack",
};
function kindOf(key: string) {
  return KIND_BY_TAB[key] ?? key;
}

const ALL_TABS = [
  { key: "mods", label: "instanceDetail.tabMods", icon: IconBox, folder: "mods" },
  { key: "shaders", label: "instanceDetail.tabShaders", icon: IconLayers, folder: "shaderpacks" },
  { key: "resourcepacks", label: "instanceDetail.tabResourcePacks", icon: IconImage, folder: "resourcepacks" },
  { key: "screenshots", label: "instanceDetail.tabScreenshots", icon: IconCamera, folder: "screenshots" },
  { key: "saves", label: "instanceDetail.tabSaves", icon: IconFolder, folder: "saves" },
  { key: "files", label: "instanceDetail.tabFiles", icon: IconHardDrive },
  { key: "logs", label: "instanceDetail.tabLogs", icon: IconFile },
  { key: "crash", label: "instanceDetail.tabCrash", icon: IconBug },
  { key: "keybinds", label: "instanceDetail.tabKeybinds", icon: IconKeyboard },
  { key: "settings", label: "instanceDetail.tabSettings", icon: IconSliders },
];

// folder-backed tabs are only shown when the corresponding folder exists;
// vanilla instances have no mods and no shaders, so hide those tabs entirely.
const tabs = computed(() =>
  ALL_TABS.filter((tabDef) => {
    if (
      (tabDef.key === "mods" || tabDef.key === "shaders") &&
      instance.value?.loader === "vanilla"
    )
      return false;
    return !tabDef.folder || folders.value[tabDef.folder] || tabDef.key === tab.value;
  })
);

// 当前 tab 不可见时（如 vanilla 实例无 mods），自动切到第一个可见 tab
watch(tabs, (list) => {
  if (list.length && !list.some((td) => td.key === tab.value)) {
    tab.value = list[0].key;
  }
});

// 支持通过 URL query 切换 tab（崩溃弹窗「查看日志」跳转到日志页、「崩溃分析」跳转到崩溃分析页）
watch(
  () => route.query.tab,
  (v) => {
    const next = Array.isArray(v) ? v[0] : v;
    if (typeof next === "string" && ALL_TABS.some((tabDef) => tabDef.key === next)) {
      tab.value = next;
    }
  }
);

// If the active tab is hidden (e.g. "mods" on vanilla), switch to first visible
watch(tabs, (ts) => {
  if (!ts.some((tabDef) => tabDef.key === tab.value) && ts.length > 0) {
    tab.value = ts[0].key;
  }
});

// 切 tab 的内容入场：各 tab 是 v-if 整体替换，原来是瞬间换块，观感很"硬"。
// 用两个同名关键帧交替（每次切 tab 翻转一次 class）强制重启动画——
// 既不额外加一层 wrapper 影响布局，也不会连带重建各 tab 组件的内部状态。
// 只做布局位移（padding-top），不动 opacity/transform：玻璃卡片对这两者
// 都敏感，动画期间磨砂会失效。
const tabSwap = ref(false);
watch(tab, () => { tabSwap.value = !tabSwap.value; });

// Sliding active-highlight indicator for the tab bar
const tabsBox = ref<HTMLElement | null>(null);
const { indicatorStyle: tabIndicatorStyle, refresh: refreshTabIndicator } = useSlidingIndicator(
  tabsBox,
  () => Array.from(tabsBox.value?.querySelectorAll<HTMLElement>(".tab") ?? []),
  () => tabs.value.findIndex((tabDef) => tabDef.key === tab.value),
  { axis: "horizontal" }
);
watch(
  () => [tab.value, tabs.value.map((tabDef) => tabDef.key).join(",")],
  () => nextTick(() => refreshTabIndicator())
);

function loaderLabel() {
  const i = instance.value;
  if (!i) return "";
  return i.loader === "vanilla" ? t("instanceDetail.vanilla") : i.loader.charAt(0).toUpperCase() + i.loader.slice(1);
}

// ---- 内容 tab：通过 ref 驱动子组件（tab 栏的检查更新/导入按钮）----
const contentRef = ref<InstanceType<typeof ContentTab> | null>(null);

// ---- 截图 tab ----
const shotFiles = ref<
  { name: string; size: number; modified: number; isDir: boolean; path: string; icon: string | null }[]
>([]);
const loadingShots = ref(false);
const previewImg = ref("");
const showPreview = ref(false);

async function loadShots() {
  loadingShots.value = true;
  try {
    const r = await api.listInstanceFiles(instanceId, "screenshots");
    shotFiles.value = r.files;
  } catch (e) {
    message.error(String(e));
  } finally {
    loadingShots.value = false;
  }
}

function assetUrl(p: string) {
  return convertFileSrc(p);
}

// ---- 页头动作 ----
async function launch() {
  const i = instance.value;
  if (!i) return;
  if (!accounts.accounts.length) {
    message.warning(t("instanceDetail.addAccountFirst"));
    accounts.showManager = true;
    return;
  }
  try {
    await instances.launch(i.id);
    message.success(t("instanceDetail.gameStarted"));
  } catch (e) {
    message.error(String(e));
  }
}

async function openFolder(sub?: string) {
  try {
    await api.openInstanceFolder(instanceId, sub);
  } catch (e) {
    message.error(String(e));
  }
}

function openTabFolder() {
  const tabDef = ALL_TABS.find((x) => x.key === tab.value);
  openFolder(tabDef?.folder);
}

// ---- 安装游戏本体（导入分享包后的实例需要）----
const tasks = useTasksStore();
// 整合包导入/安装也会在本实例上产生任务：来源文案先为「整合包：xxx」，到安装游戏本体
// 阶段变为「游戏安装 …」。两类都算本实例的安装任务，这样进度与失败（失败卡片带
// 「重新安装」按钮）都能显示在详情页。
const installTask = computed(() =>
  tasks.taskList.find((t) => {
    if (t.instanceId !== instanceId) return false;
    const source = t.source ?? "";
    return source.includes("游戏安装") || source.includes("整合包");
  })
);
const installPct = computed(() => {
  const t = installTask.value;
  if (!t) return 0;
  if (t.fraction != null) return Math.round(t.fraction * 100);
  // 下载阶段（libraries / client / loader installer）走 fileDone/fileTotal，
  // 由 download://progress 事件驱动；install 阶段（natives 解压 / forge processors）
  // 走 stepDone/stepTotal，由 install://progress 事件驱动。优先用实际文件下载进度，
  // 否则 libraries 阶段 stepDone 永远 0、进度卡住直到 done 突然 100%。
  if (t.fileTotal) return Math.round((t.fileDone / t.fileTotal) * 100);
  if (t.stepTotal) return Math.round((t.stepDone / t.stepTotal) * 100);
  return 0;
});
const installingGame = ref(false);
async function installGame() {
  installingGame.value = true;
  try {
    await instances.installGame(instanceId);
    message.success(t("instanceDetail.gameInstalled"));
  } catch (e) {
    message.error(String(e));
  } finally {
    installingGame.value = false;
  }
}

// ---- 导出分享包 ----
const showExport = ref(false);
// ---- 诊断报告 ----
const showDiag = ref(false);

function removeInstance() {
  const isSymlink = instance.value?.is_symlink;
  confirmState.value = {
    title: t("instanceDetail.deleteInstance"),
    content: isSymlink
      ? (instance.value?.source_path
        ? t("instanceDetail.deleteSymlinkContentWithPath", { path: instance.value.source_path })
        : t("instanceDetail.deleteSymlinkContent"))
      : t("instanceDetail.deleteContent"),
    positiveText: t("instanceDetail.delete"),
    onOk: async () => {
      try {
        await instances.remove(instanceId);
        message.success(t("instanceDetail.instanceDeleted"));
        router.push("/instances");
      } catch (e) {
        message.error(String(e));
      }
    },
  };
}

// —— 实例本体可以分别固定到首页和侧边栏 ——
const homePinId = computed(() => pins.makeId("instance", instanceId, instanceId, "home"));
const sidebarPinId = computed(() => pins.makeId("instance", instanceId, instanceId, "sidebar"));
function toggleInstancePin(target: PinTarget) {
  const i = instance.value;
  if (!i) return;
  void pins.toggle({
    id: pins.makeId("instance", instanceId, instanceId, target),
    type: "instance",
    target,
    instanceId,
    instanceName: i.name,
    instanceIcon: i.icon,
    mcVersion: i.mc_version,
    loader: i.loader,
    name: i.name,
    icon: null,
  }).catch((error) => message.error(String(error)));
}

// 点击遮罩关闭弹窗（document 委托兜底，naive-ui mask 机制在此环境不可靠）
const confirmCardRef = ref<HTMLElement | null>(null);
const previewCardRef = ref<HTMLElement | null>(null);
function onDocMouseDown(e: MouseEvent) {
  const t = e.target as Element | null;
  if (!t) return;
  if (t.closest(".v-binder-follower-container, .n-base-select-menu, .n-popover, .n-dropdown")) return;
  if (confirmState.value && confirmCardRef.value && !confirmCardRef.value.contains(t)) {
    confirmState.value = null;
    return;
  }
  if (showPreview.value && previewCardRef.value && !previewCardRef.value.contains(t)) {
    showPreview.value = false;
  }
}

// ---- 拖拽添加模组/光影/材质包 ----
const JAR_RE = /\.(jar|litemod)$/i;
const ZIP_RE = /\.zip$/i;
const dropOverlay = ref(false);
const dropTargetLabel = computed(() => {
  const k = tab.value;
  if (k === "mods") return t("instanceDetail.tabMods");
  if (k === "shaders") return t("instanceDetail.tabShaders");
  if (k === "resourcepacks") return t("instanceDetail.tabResourcePacks");
  return "";
});
/** 当前 tab 接受的文件扩展名正则 */
function acceptedReForCurrentTab(): RegExp | null {
  const k = tab.value;
  if (k === "mods") return JAR_RE;
  if (k === "shaders" || k === "resourcepacks") return ZIP_RE;
  return null;
}
function filterDropPaths(paths: string[]): string[] {
  const re = acceptedReForCurrentTab();
  if (!re) return [];
  return paths.filter((p) => re.test(p));
}
const dropBusy = ref(false);
async function handleDrop(paths: string[]) {
  const files = filterDropPaths(paths);
  if (!files.length) return;
  const kind = kindOf(tab.value);
  dropBusy.value = true;
  let ok = 0;
  for (const p of files) {
    try {
      await api.importLocalFile(instanceId, kind, p);
      ok++;
    } catch (e) {
      message.error(`${p.split(/[\\/]/).pop()}: ${String(e)}`);
    }
  }
  dropBusy.value = false;
  if (ok > 0) {
    message.success(t("instanceContent.droppedCount", { n: ok }));
    await contentRef.value?.reload();
  }
}

const dragScope = useTauriListenerScope();

onMounted(() => {
  document.addEventListener("mousedown", onDocMouseDown);
  loadFolders();
  void loadWishEntry();
  instanceDetailActive.value = true;
  void dragScope.observe<Event<DragDropEvent>>((handle) => getCurrentWebview().onDragDropEvent(handle), (event) => {
      const p = event.payload;
      if (p.type === "enter") {
        if (filterDropPaths(p.paths).length) dropOverlay.value = true;
      } else if (p.type === "drop") {
        dropOverlay.value = false;
        void handleDrop(p.paths);
      } else if (p.type === "leave") {
        dropOverlay.value = false;
      }
    })
    .catch(() => { /* 拖放监听不可用时忽略 */ });
});

onBeforeUnmount(() => {
  document.removeEventListener("mousedown", onDocMouseDown);
  instanceDetailActive.value = false;
});

// tab 切换时：只有截图需要父组件加载数据，其余 tab 由子组件自行加载
watch(
  () => tab.value,
  (newTab) => {
    if (newTab === "screenshots") loadShots();
  },
  { immediate: true }
);

// 实例安装完成后刷新文件夹列表（决定 tab 显示）
watch(
  () => instance.value?.installed,
  () => loadFolders(),
  { immediate: true }
);
</script>

<template>
  <div class="detail-page" data-tauri-drag-region>
  <div v-if="instance" class="detail">
    <div class="d-head glass">
      <div class="d-icon"><AppIcon :name="instance.icon" /></div>
      <div class="d-info qx-card-open">
        <h1>
          {{ instance.name }}
          <!-- 符号链接实例：只用一个图标提示，hover 展开说明（不占整行） -->
          <NPopover
            v-if="instance.is_symlink"
            trigger="hover"
            placement="bottom-start"
            :width="380"
          >
            <template #trigger>
              <span class="symlink-badge" :title="t('instanceDetail.symlinkBadge')">
                <IconExternal />
              </span>
            </template>
            <div class="symlink-tip">
              <strong>{{ t("instanceDetail.symlinkBadge") }}</strong>
              <p>
                {{ t("instanceDetail.symlinkNoticePrefix")
                }}<template v-if="instance.source_path">{{
                  t("instanceDetail.symlinkNoticeSource", { path: instance.source_path })
                }}</template
                >{{ t("instanceDetail.symlinkNoticeSuffix") }}
              </p>
            </div>
          </NPopover>
        </h1>
        <div class="d-meta">
          <span class="badge">{{ loaderLabel() }}</span>
          <span class="mc">{{ instance.mc_version }}</span>
          <span v-if="instance.loader_version" class="lv">{{ instance.loader_version }}</span>
        </div>
      </div>
      <div class="d-actions">
        <NButton type="primary" @click="launch">
          <template #icon><IconPlay /></template>
          {{ t("instanceDetail.launchGame") }}
        </NButton>
        <NButton
          v-if="instance.installed"
          :disabled="installingGame"
          title="重新安装游戏本体（启动提示缺少游戏文件时点这里）"
          @click="installGame"
        >
          <template #icon><IconPlay /></template>
          {{ installingGame ? t("instanceDetail.installing") : t("instanceDetail.installGame") }}
        </NButton>
        <button
          class="qx-btn pin"
          :class="{ active: pins.isPinned(homePinId) }"
          :title="pins.isPinned(homePinId) ? t('instanceDetail.unpinHome') : t('instanceDetail.pinHome')"
          @click="toggleInstancePin('home')"
        >
          <IconMapPin />
        </button>
        <button
          class="qx-btn pin"
          :class="{ active: pins.isPinned(sidebarPinId) }"
          :title="pins.isPinned(sidebarPinId) ? t('instanceDetail.unpinSidebar') : t('instanceDetail.pinSidebar')"
          @click="toggleInstancePin('sidebar')"
        >
          <IconLayout />
        </button>
        <button class="qx-btn" :title="t('instanceDetail.openGameFolder')" @click="openFolder()">
          <IconFolder />
        </button>
        <button class="qx-btn" :title="t('instanceDetail.exportPack')" @click="showExport = true">
          <IconExternal />
        </button>
        <button class="qx-btn" :title="t('instanceDetail.genDiagReport')" @click="showDiag = true">
          <IconInfo />
        </button>
        <button class="qx-btn qx-btn--danger" :title="t('instanceDetail.deleteInstance')" @click="removeInstance">
          <IconTrash />
        </button>
      </div>
    </div>

    <!-- 安装中：显示进度 -->
    <div v-if="installTask && !installTask.finished" class="not-installed glass installing">
      <div class="install-progress">
        <h3>{{ t("instanceDetail.installing") }}</h3>
        <p class="stage-msg">{{ installTask.message }}</p>
        <div class="bar">
          <div class="fill" :style="{ width: installPct + '%' }"></div>
        </div>
        <div class="bar-info">
          <span>{{ installPct }}%</span>
          <span v-if="installTask.stepTotal">{{ installTask.stepDone }} / {{ installTask.stepTotal }}</span>
          <span v-else-if="installTask.fileTotal">{{ installTask.fileDone }} / {{ installTask.fileTotal }}</span>
        </div>
      </div>
    </div>

    <!-- 安装失败：显示原因 + 重新安装 -->
    <div
      v-else-if="installTask && installTask.finished && installTask.ok === false"
      class="not-installed glass failed"
    >
      <div>
        <h3>{{ t("instanceDetail.installFailed") }}</h3>
        <p>{{ installTask.message }}</p>
      </div>
      <NButton type="primary" :disabled="installingGame" @click="installGame">
        <template #icon><IconPlay /></template> {{ t("instanceDetail.reinstall") }}
      </NButton>
    </div>

    <!-- 未安装：安装按钮 -->
    <div v-else-if="!instance.installed" class="not-installed glass">
      <div>
        <h3>{{ t("instanceDetail.gameNotInstalledTitle") }}</h3>
        <p>{{ t("instanceDetail.gameNotInstalledDesc", { version: instance.mc_version }) }}</p>
      </div>
      <NButton type="primary" :disabled="installingGame" @click="installGame">
        <template #icon><IconPlay /></template> {{ installingGame ? t("instanceDetail.installing") : t("instanceDetail.installGame") }}
      </NButton>
    </div>

    <div v-if="wishEntry" class="wish-link glass">
      <div class="wish-link-info">
        <strong>AI 生成的整合包</strong>
        <span>
          {{ wishEntry.name }} · {{ (wishEntry.pack?.mods || []).length }} 个模组 ·
          {{ wishEntry.messages?.length || 0 }} 条对话
        </span>
      </div>
      <NButton type="primary" @click="continueWishEdit">继续用 AI 修改</NButton>
    </div>

    <div class="detail-tabs-row">
    <div ref="tabsBox" v-segmented="{ label: t('page.instanceDetail'), panel: 'instance-tab-panel', animatePanel: false }" class="tabs qx-seg">
      <div class="qx-seg__indicator" :style="tabIndicatorStyle"></div>
      <button
        v-for="tabItem in tabs"
        :key="tabItem.key"
        class="tab"
        :class="{ active: tab === tabItem.key }"
        @click="tab = tabItem.key"
      >
        <component :is="tabItem.icon" />
        {{ t(tabItem.label) }}
      </button>
    </div>
      <div class="tab-right">
        <template v-if="CONTENT_TABS.includes(tab)">
          <button v-if="tab === 'mods'" class="mini-btn icon-only" :title="t('instanceContent.depCheck')" :disabled="contentRef?.checkingDeps" @click="contentRef?.runDepCheck()">
            <IconCheck />
          </button>
          <button v-if="contentRef?.updatesCount" class="mini-btn icon-only" :title="t('instanceContent.updateAll')" :disabled="contentRef?.updatingAll" @click="contentRef?.updateAll()">
            <IconDownload />
            <span class="upd-n">{{ contentRef?.updatesCount }}</span>
          </button>
          <button v-if="contentRef?.snapshotsCount" class="mini-btn icon-only" :title="t('instanceContent.snapshotHistory')" @click="contentRef?.openSnapshots()">
            <IconClock />
          </button>
          <button class="mini-btn icon-only" :title="t('instanceDetail.checkUpdates')" :disabled="contentRef?.checkingUpdates" @click="contentRef?.checkUpdates()">
            <IconRefresh />
          </button>
          <button class="mini-btn icon-only" :title="t('instanceDetail.importLocal')" @click="contentRef?.importLocal()"><IconPlus /></button>
        </template>
        <template v-if="tab !== 'logs' && tab !== 'settings'">
          <button class="mini-btn icon-only" :title="t('instanceDetail.openFolder')" @click="openTabFolder"><IconFolder /></button>
        </template>
      </div>
    </div>

    <div id="instance-tab-panel" class="tab-body" :class="tabSwap ? 'tab-swap-b' : 'tab-swap-a'" role="tabpanel">
      <!-- mods / resourcepacks / shaders -->
      <ContentTab
        v-if="CONTENT_TABS.includes(tab)"
        ref="contentRef"
        :instance-id="instanceId"
        :kind="kindOf(tab)"
      />

      <!-- screenshots -->
      <template v-if="tab === 'screenshots'">
        <div v-if="loadingShots" class="center">{{ t("instanceDetail.loading") }}</div>
        <div v-else-if="!shotFiles.length" class="qx-empty glass">
          <p>{{ t("instanceDetail.noScreenshots") }}</p>
          <button class="qx-btn" @click="openTabFolder"><IconFolder /> {{ t("instanceDetail.openScreenshotsFolder") }}</button>
        </div>
        <div v-else class="shot-grid">
          <div
            v-for="f in shotFiles.filter((x) => !x.isDir)"
            :key="f.name"
            class="shot-card glass clickable"
            @click="previewImg = assetUrl(f.path); showPreview = true"
          >
            <img :src="assetUrl(f.path)" class="shot-img" alt="" loading="lazy" />
            <div class="shot-info">
              <div class="shot-name text-ellipsis">{{ f.name }}</div>
              <div class="shot-meta">{{ fmtSize(f.size) }} · {{ fmtDate(f.modified) }}</div>
            </div>
          </div>
        </div>
      </template>

      <!-- 世界：单人游戏 / 多人游戏 -->
      <SavesTab v-if="tab === 'saves'" :instance-id="instanceId" />

      <!-- files -->
      <template v-if="tab === 'files'">
        <FileManager :instance-id="instanceId" />
      </template>

      <!-- logs -->
      <template v-if="tab === 'logs'">
        <LogViewer :instance-id="instanceId" />
      </template>

      <!-- crash analysis -->
      <template v-if="tab === 'crash'">
        <CrashAnalyzer :instance-id="instanceId" />
      </template>

      <!-- keybinds -->
      <KeybindTab v-if="tab === 'keybinds'" :instance-id="instanceId" />

      <!-- settings -->
      <SettingsTab v-if="tab === 'settings'" :instance-id="instanceId" />
    </div>

    <!-- confirm dialog -->
    <n-modal
      :show="confirmState !== null"
      preset="card"
      :title="confirmState?.title ?? ''"
      style="width: 420px; max-width: 92vw"
      :mask-closable="true"
      :close-on-esc="true"
      @update:show="(v: boolean) => { if (!v) confirmState = null; }"
      @mask-click="confirmState = null"
    >
      <div v-if="confirmState" ref="confirmCardRef" style="display: flex; flex-direction: column; gap: 16px;">
        <div style="font-size: 14px; color: var(--text-2); line-height: 1.6;">{{ confirmState.content }}</div>
        <div style="display: flex; justify-content: flex-end; gap: 10px;">
          <n-button @click="confirmState = null">{{ t("instanceDetail.cancel") }}</n-button>
          <n-button type="error" :loading="confirmLoading" @click="handleConfirm">{{ confirmState.positiveText }}</n-button>
        </div>
      </div>
    </n-modal>

    <!-- screenshot preview -->
    <n-modal
      v-model:show="showPreview"
      preset="card"
      :title="t('instanceDetail.screenshotPreview')"
      style="width: min(860px, 92vw)"
      :mask-closable="true"
      :close-on-esc="true"
      @mask-click="showPreview = false"
    >
      <img ref="previewCardRef" :src="previewImg" class="preview-img" alt="" />
    </n-modal>

    <ExportDialog :instance-id="instanceId" :instance-name="instance?.name ?? 'instance'" v-model:show="showExport" />

    <DiagnosticsDialog
      v-model:show="showDiag"
      :instance-id="instanceId"
      :instance-name="instance?.name ?? null"
    />

    <!-- 拖拽添加模组/光影/材质包遮罩 -->
    <Teleport to="body">
      <div v-if="dropOverlay" class="drop-overlay">
        <div class="drop-card glass">
          <IconPlus />
          <span>{{ t("instanceContent.dropHint", { target: dropTargetLabel }) }}</span>
        </div>
      </div>
    </Teleport>
  </div>
  <div v-else class="center">{{ t("instanceDetail.notFound") }}</div>
  </div>
</template>

<style scoped>
.wish-link {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  border-radius: var(--r-lg);
  padding: 10px 14px;
  margin-bottom: 12px;
}
.wish-link-info {
  display: flex;
  flex-direction: column;
  gap: 3px;
  font-size: 12px;
}
.wish-link-info span {
  opacity: 0.7;
}
.detail-page {
  min-height: 100%;
}
.detail {
  display: flex;
  flex-direction: column;
  gap: 16px;
}
.d-head {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 20px 24px;
}
/* 符号链接实例标记：标题旁边的小图标，hover 才展开说明 */
.symlink-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  margin-left: 8px;
  border-radius: var(--r-sm);
  vertical-align: middle;
  color: var(--warn);
  background: rgba(232, 163, 61, 0.14);
  border: 1px solid rgba(232, 163, 61, 0.35);
  cursor: help;
  transition: background 0.12s, transform 0.1s;
}
.symlink-badge:hover {
  background: rgba(232, 163, 61, 0.24);
}
.symlink-badge svg {
  width: 13px;
  height: 13px;
}
.symlink-tip strong {
  display: block;
  margin-bottom: 6px;
  font-size: var(--fs-xs);
  color: var(--warn);
}
.symlink-tip p {
  margin: 0;
  font-size: var(--fs-xs);
  line-height: 1.7;
  word-break: break-all;
}
.d-icon {
  width: 56px;
  height: 56px;
  border-radius: var(--r-lg);
  overflow: hidden;
  background: transparent;
  position: relative;
  font-size: var(--fs-xl);
  color: var(--accent);
  flex-shrink: 0;
  box-sizing: border-box;
}
.d-icon :deep(.app-icon) {
  position: absolute;
  inset: 0;
}
.d-info {
  flex: 1;
  min-width: 0;
}
.d-info h1 {
  margin: 0 0 6px;
  /* 详情页主标题与 .qx-page-title 同档（20），此前是 21 与其它页差 1px */
  font-size: var(--fs-lg);
  line-height: 1.2;
}
.d-meta {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: var(--fs-xs);
}
.badge {
  background: var(--accent-16);
  color: var(--accent);
  border-radius: var(--r-xs);
  padding: 1px 8px;
  font-weight: 600;
}
.mc {
  color: var(--text-2);
  font-weight: 600;
}
.lv {
  color: var(--text-3);
}
.d-actions {
  display: flex;
  gap: 8px;
}
.pin.active {
  color: var(--accent);
  border-color: var(--accent-04);
  background: var(--accent-soft);
}
.not-installed {
  padding: 20px 24px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 16px;
  border-color: rgba(224, 160, 48, 0.35);
}
.not-installed h3 {
  margin: 0 0 4px;
  font-size: var(--fs-md);
  color: var(--warn);
}
.not-installed p {
  margin: 0;
  color: var(--text-2);
  font-size: var(--fs-sm);
}
.not-installed.installing {
  border-color: var(--accent-40);
}
.not-installed.installing h3 {
  color: var(--accent);
}
.not-installed.failed {
  border-color: var(--danger-40);
}
.not-installed.failed h3 {
  color: var(--danger);
}
.install-progress {
  flex: 1;
  min-width: 0;
}
.stage-msg {
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  margin-bottom: 8px !important;
}
.bar {
  height: 6px;
  border-radius: var(--r-xs);
  background: var(--w-08);
  overflow: hidden;
}
.fill {
  height: 100%;
  border-radius: var(--r-xs);
  background: linear-gradient(90deg, var(--accent-deep), var(--accent));
  transition: width 0.3s ease;
}
.bar-info {
  display: flex;
  justify-content: space-between;
  font-size: var(--fs-2xs);
  color: var(--text-3);
  font-variant-numeric: tabular-nums;
  gap: 12px;
  margin-top: 5px;
}
/* 页面级标签栏：容器 / 按钮 / 滑块的尺寸与配色全走全局 .qx-seg，
   这里只保留「占满整行、右侧操作区靠右」这条布局差异 */
.tabs {
  display: flex;
  align-items: center;
}
.detail-tabs-row { display: flex; align-items: center; flex-wrap: wrap; gap: var(--sp-2); }
.tab-swap-a { animation: tab-swap-a 0.16s var(--ease-out) both; }
.tab-swap-b { animation: tab-swap-b 0.16s var(--ease-out) both; }

@keyframes tab-swap-a {
  from { padding-top: 8px; }
  to { padding-top: 0; }
}

@keyframes tab-swap-b {
  from { padding-top: 8px; }
  to { padding-top: 0; }
}
.tab-right {
  margin-left: auto;
  display: flex;
  gap: 6px;
  flex-shrink: 0;
}
.upd-n {
  background: var(--accent);
  color: var(--accent-contrast);
  border-radius: var(--r-md);
  font-size: var(--fs-2xs);
  padding: 0 6px;
}
.center {
  padding: 60px;
  text-align: center;
  color: var(--text-3);
}
.shot-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: 12px;
}
.shot-card {
  overflow: hidden;
  padding: 0;
  box-shadow: var(--card-shadow);
  transition: transform 0.18s ease, box-shadow 0.18s ease, background 0.12s ease, border-color 0.12s ease;
}
.shot-card:hover:not(:active) {
  box-shadow: var(--card-shadow-hover);
}
.shot-img {
  width: 100%;
  aspect-ratio: 16 / 9;
  object-fit: cover;
  display: block;
  background: var(--k-30);
}
.shot-info {
  padding: 8px 10px;
}
.shot-name {
  font-size: var(--fs-xs);
  font-weight: 600;
  margin-bottom: 3px;
}
.shot-meta {
  font-size: var(--fs-2xs);
  color: var(--text-3);
}
.preview-img {
  width: 100%;
  max-height: 70vh;
  object-fit: contain;
  border-radius: var(--r-sm);
  background: var(--k-40);
}

/* —— 拖拽遮罩 —— */
.drop-overlay {
  position: fixed;
  inset: 0;
  z-index: var(--z-local-dialog);
  display: flex;
  align-items: center;
  justify-content: center;
  background: rgba(0, 0, 0, 0.35);
  pointer-events: none;
}
.drop-card {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 20px 28px;
  border-radius: var(--r-lg);
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--accent);
  box-shadow: 0 12px 40px var(--k-50);
}
.drop-card svg { width: 22px; height: 22px; }
</style>
