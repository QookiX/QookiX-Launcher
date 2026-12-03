<script setup lang="ts">
import UiStatus from "../components/UiStatus.vue";
import { ref, onMounted, onBeforeUnmount, watch, nextTick, computed } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useI18n } from "vue-i18n";
import { useRoute, useRouter } from "vue-router";
import { NPopover, NModal, NSelect, NButton, useMessage } from "naive-ui";
import { IconFolder, IconClock } from "../components/icons";
import { useShimuStore } from "../stores/shimu";
import { useInstancesStore } from "../stores/instances";
import { api } from "../api";
import {
  loadSchematicResources,
  type SchematicResources,
  type BlockState,
} from "../composables/useSchematicResources";
import {
  createSchematicRenderer,
  parseChunkData,
  type SchematicRenderer,
  type ViewMode,
} from "../composables/useSchematicRenderer";
import { createSchematicWorkerPool, type SchematicWorkerPool } from "../composables/useSchematicWorkerPool";
import { createPreviewLifetime } from "../composables/previewLifetime";

const { t } = useI18n();
const message = useMessage();

// 拾木空间（投影帖子来源）：配置由「下载投影」跳转后的投影库使用
const shimu = useShimuStore();
const instancesStore = useInstancesStore();
const route = useRoute();
const router = useRouter();

/** 「添加到游戏」：把当前打开的投影复制到所选实例的 schematics 目录 */
const addToGameModal = ref(false);
const addToGameInstanceId = ref<string | null>(null);
const addToGameBusy = ref(false);
const instanceOptions = computed(() =>
  instancesStore.instances.map((i) => ({ label: i.name, value: i.id }))
);

async function openAddToGame() {
  if (!currentPath) {
    message.warning(t("toolbox.schematicNotOpened"));
    return;
  }
  void instancesStore.load();
  addToGameInstanceId.value = null;
  addToGameModal.value = true;
}

async function confirmAddToGame() {
  if (!currentPath || !addToGameInstanceId.value) return;
  addToGameBusy.value = true;
  try {
    const filename = manifest.value?.fileName ?? undefined;
    await api.copyFileToInstanceSchematics(currentPath, addToGameInstanceId.value, filename);
    const inst = instancesStore.get(addToGameInstanceId.value);
    message.success(t("toolbox.schematicAdded", { name: inst?.name ?? addToGameInstanceId.value }));
    addToGameModal.value = false;
  } catch (e) {
    message.error(String(e));
  } finally {
    addToGameBusy.value = false;
  }
}

/**
 * 「下载投影」：跳到发现页的「投影」分类挑帖子下载。
 * 那边下载完会带 `?open=<本地路径>` 跳回本页直接预览。
 */
function openShimuLibrary() {
  void router.push({ path: "/browse", query: { type: "shimu" } });
}

/**
 * 投影库下载完会带着 `?open=<本地路径>` 跳回来，这里直接打开预览；
 * 打开后立即清掉 query，避免刷新 / 前进后退时重复解析同一个文件。
 */
async function openFromQuery() {
  const p = route.query.open;
  if (typeof p !== "string" || !p) return;
  void router.replace({ path: route.path, query: {} });
  await openSchematic({ kind: "external", path: p });
}

interface PreviewManifest {
  sessionId: string;
  fileName: string;
  format: string;
  formatVersion: number;
  dataVersion: number | null;
  name: string | null;
  description: string | null;
  author: string | null;
  createdAt: number | null;
  modifiedAt: number | null;
  min: [number, number, number];
  max: [number, number, number];
  size: [number, number, number];
  blockCount: number;
  entityCount: number;
  blockEntityCount: number;
  palette: BlockState[];
  materials: { name: string; count: number }[];
  regions: {
    id: string;
    name: string;
    origin: [number, number, number];
    size: [number, number, number];
    min: [number, number, number];
    max: [number, number, number];
    blockCount: number;
    chunks: { position: [number, number, number]; nonAirBlocks: number }[];
  }[];
  warnings: string[];
}

const manifest = ref<PreviewManifest | null>(null);
const loading = ref(false);
const loadProgress = ref(0);
const loadTotal = ref(0);
/** 当前阶段文案：准备资源 / 解析 / 生成模型 */
const loadLabel = ref("");
const error = ref<string | null>(null);
const layerY = ref<number | null>(null);
const viewMode = ref<ViewMode>("orbit");
const walkLocked = ref(false);
const walkSpeed = ref(8);
const showMaterialsModal = ref(false);

const canvasRef = ref<HTMLCanvasElement | null>(null);
let renderer: SchematicRenderer | null = null;
/** 创建 renderer 时绑定的 canvas。模板里的 canvas 一旦重新挂载就是新元素，
 *  旧 renderer 会继续往脱离文档的旧画布上画（界面一片空白），靠它来判断 */
let rendererCanvas: HTMLCanvasElement | null = null;
let resources: SchematicResources | null = null;
let resourceLoad: Promise<SchematicResources> | null = null;
let workerPool: SchematicWorkerPool | null = null;
let resizeObserver: ResizeObserver | null = null;
const preview = createPreviewLifetime((sessionId) => invoke("schematic_preview_close", { sessionId }));

// —— 最近打开 ——
interface RecentFile {
  path: string;
  name: string;
  format: string;
  size: [number, number, number];
  blockCount: number;
  at: number;
}
const RECENT_KEY = "qookix.schematic.recent";
const recentFiles = ref<RecentFile[]>([]);

function loadRecent() {
  try {
    const raw = localStorage.getItem(RECENT_KEY);
    const arr = raw ? JSON.parse(raw) : [];
    recentFiles.value = Array.isArray(arr) ? arr.slice(0, 20) : [];
  } catch {
    recentFiles.value = [];
  }
}

function pushRecent(m: PreviewManifest, path: string) {
  const item: RecentFile = {
    path,
    name: m.name ?? m.fileName,
    format: m.format,
    size: m.size,
    blockCount: m.blockCount,
    at: Date.now(),
  };
  recentFiles.value = [item, ...recentFiles.value.filter((r) => r.path !== path)].slice(0, 20);
  try {
    localStorage.setItem(RECENT_KEY, JSON.stringify(recentFiles.value));
  } catch { /* ignore */ }
}

function clearRecent() {
  recentFiles.value = [];
  try { localStorage.removeItem(RECENT_KEY); } catch { /* ignore */ }
}

async function openRecent(r: RecentFile) {
  await openSchematic({ kind: "external", path: r.path });
}

function ensureResources() {
  if (resourceLoad) return resourceLoad;
  const load = loadSchematicResources().then((loaded) => {
    if (resourceLoad !== load) {
      loaded.texture.dispose();
      throw new DOMException("Schematic preview closed", "AbortError");
    }
    resources = loaded;
    return loaded;
  }).catch((reason) => {
    if (resourceLoad === load) resourceLoad = null;
    throw reason;
  });
  resourceLoad = load;
  return load;
}

async function pickAndOpen() {
  const path = await openDialog({
    multiple: false,
    filters: [
      { name: t("common.filterSchematics"), extensions: ["litematic", "schem", "schematic"] },
    ],
  });
  if (!path || typeof path !== "string") return;
  await openSchematic({ kind: "external", path });
}

let currentPath: string | null = null;

async function openSchematic(source: { kind: string; path?: string; instanceId?: string; relativePath?: string }) {
  const opening = preview.beginOpen();
  if (opening.aborted) return;
  if (loading.value) {
    workerPool?.dispose();
    workerPool = null;
  }
  loading.value = true;
  error.value = null;
  // ⚠️ 不要在这里把 manifest 清成 null：画布是 `<div v-if="manifest">` 里的，
  // 清空会让它整个被卸载，等新 manifest 回来时挂上来的是**另一个 canvas 元素**，
  // 而 renderer 还捏着已经脱离文档的那个在画 —— 于是"已经打开着的模型"再点
  // 最近打开，画面就一片空白（WebGL 内容画到没人看的旧画布上了）。
  // 保留旧 manifest，画布原地复用，加载期间照旧显示进度条。
  loadProgress.value = 0;
  loadTotal.value = 0;
  // 首次打开要提取客户端资源（几秒的重活），必须给出反馈，
  // 否则界面看起来就是"空白 + 卡死"
  loadLabel.value = t("toolbox.schematicPreparing");
  let acceptedId: string | undefined;
  try {
    const opened = await preview.open(opening, () => invoke<PreviewManifest>("schematic_preview_open", { source }));
    if (!opened || opening.aborted) return;
    const { manifest: m, session } = opened;
    acceptedId = session.id;
    currentPath = source.path ?? null;
    manifest.value = m;

    const res = await ensureResources();
    if (opening.aborted) return;
    loadLabel.value = t("toolbox.schematicMeshing");

    await nextTick();
    if (opening.aborted) return;
    const canvas = canvasRef.value;
    if (!canvas) throw new Error("Canvas not ready");
    // 兜底：万一 canvas 元素被换掉（模板结构变动 / 重新挂载），旧 renderer
    // 画的是脱离文档的旧画布，必须整块重建，不然界面永远是空的
    if (renderer && rendererCanvas !== canvas) {
      renderer.dispose();
      renderer = null;
    }
    if (renderer) {
      renderer.clearChunks();
    } else {
      renderer = createSchematicRenderer(canvas);
      rendererCanvas = canvas;
      renderer.onLockChange((locked) => {
        walkLocked.value = locked;
      });
      renderer.onSpeedChange((speed) => { walkSpeed.value = speed; });
    }
    const wrapper = canvas.parentElement;
    if (wrapper && wrapper.clientWidth > 0 && wrapper.clientHeight > 0) {
      renderer.resize(wrapper.clientWidth, wrapper.clientHeight);
    }
    // 换了个投影就把分层切片收回去：上一份的层数是按它自己的高度设的，
    // 留到新模型上可能只显示最底下几层，看着也像"空的"
    layerY.value = null;
    renderer.setLayerSlice(null);
    // 同理：上一份的漫游镜头位置对新模型没意义，直接回到正视角
    renderer.forceOrbit();
    viewMode.value = "orbit";
    renderer.fitCamera(m.min, m.max);

    if (!workerPool) {
      const workerCount = Math.min(navigator.hardwareConcurrency ?? 4, 8);
      workerPool = createSchematicWorkerPool(workerCount);
    }
    const pool = workerPool;
    const scene = renderer;
    await pool.init(res.resourceBase);
    if (opening.aborted) return;

    const allChunks: { regionId: string; position: [number, number, number] }[] = [];
    for (const region of m.regions) {
      for (const chunk of region.chunks) {
        if (chunk.nonAirBlocks > 0) {
          allChunks.push({ regionId: region.id, position: chunk.position });
        }
      }
    }
    loadTotal.value = allChunks.length;

    // 调色板只下发一次，之后每个区块只传方块数据
    pool.setPalette(m.palette);
    scene.requestRender();

    // 分批复用固定数量的并发，而不是几千个请求一起打出去：
    // 一次性并发会挤爆 IPC，进度条也刷不动
    const CONCURRENCY = Math.max(4, Math.min(navigator.hardwareConcurrency ?? 4, 12));
    let cursor = 0;
    let sinceRender = 0;
    const runOne = async () => {
      while (!opening.aborted && !session.signal.aborted && cursor < allChunks.length) {
        const c = allChunks[cursor++];
        const buf = await invoke<ArrayBuffer>("schematic_preview_read_chunk", {
          sessionId: m.sessionId,
          regionId: c.regionId,
          position: c.position,
        });
        if (opening.aborted || session.signal.aborted) return;
        const { blocks, neighbors } = parseChunkData(buf);
        const { opaque, translucent } = await pool.buildMesh(c.position, blocks, neighbors);
        if (opening.aborted || session.signal.aborted) return;
        scene.setChunkFromMeshData(c.position, opaque, translucent, res.texture);
        loadProgress.value++;
        // 每 16 个区块刷一次画面就够，逐个刷屏反而更慢
        if (++sinceRender >= 16) {
          sinceRender = 0;
          scene.requestRender();
        }
      }
    };
    await Promise.all(Array.from({ length: Math.min(CONCURRENCY, allChunks.length) }, runOne));
    if (opening.aborted) return;
    scene.requestRender();

    if (currentPath) pushRecent(m, currentPath);
  } catch (e) {
    if (!opening.aborted) {
      if (acceptedId) preview.close(acceptedId);
      workerPool?.dispose();
      workerPool = null;
      error.value = String(e);
    }
  } finally {
    if (!opening.aborted) loading.value = false;
  }
}

function toggleViewMode() {
  if (!renderer) return;
  const next: ViewMode = viewMode.value === "orbit" ? "walk" : "orbit";
  renderer.setViewMode(next);
  viewMode.value = next;
  renderer.requestRender();
}

function resetCamera() {
  renderer?.resetCamera();
}

function blockIconStyle(blockName: string): Record<string, string> | null {
  if (!resources) return null;
  const rect = resources.getBlockIconRect(blockName);
  if (!rect) return null;
  const [x, y, w, h] = rect;
  const size = 24;
  const sq = Math.min(w, h);
  const scale = size / sq;
  return {
    width: `${size}px`,
    height: `${size}px`,
    backgroundImage: `url(${resources.atlasUrl})`,
    backgroundPosition: `${-x * scale}px ${-y * scale}px`,
    backgroundSize: `${resources.atlasWidth * scale}px ${resources.atlasHeight * scale}px`,
    imageRendering: "pixelated",
    flex: "none",
  };
}

function setupResizeObserver() {
  if (!canvasRef.value) return;
  resizeObserver = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const { width, height } = entry.contentRect;
      if (width > 0 && height > 0) {
        renderer?.resize(width, height);
        renderer?.requestRender();
      }
    }
  });
  resizeObserver.observe(canvasRef.value.parentElement ?? canvasRef.value);
}

watch(layerY, (y) => {
  renderer?.setLayerSlice(y);
  renderer?.requestRender();
});

onMounted(() => {
  loadRecent();
  setupResizeObserver();
  void shimu.init();
  void openFromQuery();
});

// 页面已经开着时（例如从投影库返回）再收到 ?open= 也能打开
watch(
  () => route.query.open,
  (v) => {
    if (v) void openFromQuery();
  }
);

onBeforeUnmount(() => {
  preview.dispose();
  resizeObserver?.disconnect();
  renderer?.dispose();
  renderer = null;
  rendererCanvas = null;
  workerPool?.dispose();
  workerPool = null;
  resourceLoad = null;
  resources?.texture.dispose();
  resources = null;
});
</script>

<template>
  <div class="schematic-view" data-tauri-drag-region>
    <!-- 参数栏 -->
    <div class="glass qx-toolbar param-bar">
      <NButton type="primary" :loading="loading" @click="pickAndOpen" :disabled="loading">
        <template #icon><IconFolder /></template> {{ loading ? t("toolbox.schematicLoading") : t("toolbox.schematicOpen") }}
      </NButton>
      <NPopover trigger="click" placement="bottom-start" :width="320">
        <template #trigger>
          <NButton :disabled="!recentFiles.length">
            <template #icon><IconClock /></template> {{ t("toolbox.schematicRecent") }}({{ recentFiles.length }})
          </NButton>
        </template>
        <div class="recent-panel">
          <div class="recent-head">
            <span>{{ t("toolbox.schematicRecent") }}</span>
            <button class="link-btn" @click="clearRecent">{{ t("toolbox.schematicClearRecent") }}</button>
          </div>
          <div v-if="!recentFiles.length" class="muted">{{ t("toolbox.schematicNoRecent") }}</div>
          <button
            v-for="(r, i) in recentFiles"
            :key="i"
            class="recent-item"
            @click="openRecent(r)"
          >
            <span class="rf-name">{{ r.name }}</span>
            <span class="rf-meta">{{ r.format }} · {{ r.size[0] }}×{{ r.size[1] }}×{{ r.size[2] }} · {{ r.blockCount.toLocaleString() }}</span>
          </button>
        </div>
      </NPopover>

      <!-- 拾木空间账号入口已隐藏（登录/账号状态在发现页的「投影」分类里展示），
           这里只留一个「下载投影」入口 -->
      <span class="param-sep" />
      <NButton

        :title="t('shimu.downloadSchematicHint')"
        @click="openShimuLibrary"
        :disabled="loading"
      >
        {{ t("shimu.downloadSchematic") }}
      </NButton>
    </div>

    <UiStatus v-if="error" kind="error" :text="error" compact />
    <UiStatus v-if="loading && !manifest" kind="loading" :text="loadLabel || t('toolbox.schematicLoading')" />

    <!-- 主预览区 -->
    <div v-if="manifest" class="map-wrap glass qx-enter">
      <!-- 预览画布区 -->
      <div class="canvas-area">
        <canvas ref="canvasRef"></canvas>

        <!-- 漫游提示 -->
        <div v-if="viewMode === 'walk' && !walkLocked" class="walk-hint">
          {{ t("toolbox.schematicWalkHint") }}
        </div>
        <div v-if="viewMode === 'walk' && walkLocked" class="walk-status">
          {{ t("toolbox.schematicWalkSpeed") }}: {{ walkSpeed }}
        </div>

        <!-- 加载进度：准备资源阶段还没总数，用不确定进度条 -->
        <div v-if="loading" class="map-progress">
          <div class="progress-head">
            <span>{{ loadLabel || t("toolbox.schematicLoading") }}</span>
            <span v-if="loadTotal > 0" class="mono">{{ loadProgress }} / {{ loadTotal }}</span>
          </div>
          <div class="progress-track" :class="{ indeterminate: loadTotal === 0 }">
            <i :style="loadTotal > 0 ? { width: `${(loadProgress / loadTotal) * 100}%` } : {}" />
          </div>
        </div>
      </div>

      <!-- 右侧控制面板（同级） -->
      <aside class="map-side">
        <h3 class="panel-title">{{ t("toolbox.schematicControls") }}</h3>
        <div class="side-row">
          <button class="mini-btn" @click="toggleViewMode" :disabled="loading">
            {{ viewMode === "orbit" ? t("toolbox.schematicWalkMode") : t("toolbox.schematicOrbitMode") }}
          </button>
          <button class="mini-btn" @click="resetCamera" :disabled="loading">
            {{ t("toolbox.schematicResetCamera") }}
          </button>
        </div>
        <label class="layer-control">
          <input
            type="range"
            :min="manifest.min[1]"
            :max="manifest.max[1]"
            :value="layerY ?? manifest.max[1]"
            @input="layerY = Number(($event.target as HTMLInputElement).value) === manifest.max[1] ? null : Number(($event.target as HTMLInputElement).value)"
          />
          <span class="tiny">{{ t("toolbox.schematicLayerSlice") }}: {{ layerY ?? "—" }}</span>
        </label>

        <div class="layer-sep" />

        <div class="info-section">
          <div class="info-item">
            <span class="label">{{ t("toolbox.schematicFileName") }}</span>
            <span class="value">{{ manifest.fileName }}</span>
          </div>
          <div class="info-item">
            <span class="label">{{ t("toolbox.schematicFormat") }}</span>
            <span class="value">{{ manifest.format }} v{{ manifest.formatVersion }}</span>
          </div>
          <div class="info-item">
            <span class="label">{{ t("toolbox.schematicSize") }}</span>
            <span class="value">{{ manifest.size[0] }} × {{ manifest.size[1] }} × {{ manifest.size[2] }}</span>
          </div>
          <div class="info-item">
            <span class="label">{{ t("toolbox.schematicBlockCount") }}</span>
            <span class="value">{{ manifest.blockCount.toLocaleString() }}</span>
          </div>
          <div class="info-item" v-if="manifest.name">
            <span class="label">{{ t("toolbox.schematicName") }}</span>
            <span class="value">{{ manifest.name }}</span>
          </div>
          <div class="info-item" v-if="manifest.author">
            <span class="label">{{ t("toolbox.schematicAuthor") }}</span>
            <span class="value">{{ manifest.author }}</span>
          </div>
        </div>

        <div v-if="manifest.materials.length" class="materials-section">
          <div class="layer-sep" />
          <button class="mini-btn materials-btn" @click="showMaterialsModal = true">
            {{ t("toolbox.schematicMaterials") }} ({{ manifest.materials.length }})
          </button>
        </div>

        <div class="add-to-game-section">
          <div class="layer-sep" />
          <button
            class="mini-btn primary materials-btn"
            @click="openAddToGame"
            :disabled="!manifest || loading"
          >
            {{ t("toolbox.schematicAddToGame") }}
          </button>
        </div>
      </aside>
    </div>

    <!-- 材料统计模态框 -->
    <NModal
      v-model:show="showMaterialsModal"
      preset="card"
      :title="t('toolbox.schematicMaterials')"
      class="materials-modal"
      :bordered="false"
      size="huge"
    >
      <div class="materials-modal-list">
        <div v-for="m in manifest?.materials ?? []" :key="m.name" class="materials-modal-item">
          <div class="mat-icon" :style="blockIconStyle(m.name) ?? {}" v-if="blockIconStyle(m.name)"></div>
          <div class="mat-icon mat-icon-fallback" v-else></div>
          <span class="mat-name">{{ m.name.replace("minecraft:", "") }}</span>
          <span class="mat-count">{{ m.count.toLocaleString() }}</span>
        </div>
      </div>
    </NModal>

    <!-- 添加到游戏：选择实例 -->
    <NModal
      v-model:show="addToGameModal"
      preset="card"
      :title="t('toolbox.schematicSelectInstance')"
      style="max-width: 420px"
      :bordered="false"
      size="small"
    >
      <div v-if="!instanceOptions.length" class="muted">{{ t("toolbox.schematicNoInstance") }}</div>
      <div v-else class="picker-row">
        <n-select
          v-model:value="addToGameInstanceId"
          :options="instanceOptions"
          :placeholder="t('toolbox.schematicSelectInstance')"
          filterable
        />
        <n-button
          type="primary"
          :loading="addToGameBusy"
          :disabled="!addToGameInstanceId"
          @click="confirmAddToGame"
        >
          {{ t("toolbox.schematicAddToGame") }}
        </n-button>
      </div>
    </NModal>

    <!-- 空状态：最近打开 -->
    <div v-if="!manifest && !loading && !error" class="empty-state glass">
      <div v-if="recentFiles.length" class="recent-grid">
        <h3>{{ t("toolbox.schematicRecent") }}</h3>
        <div class="recent-cards">
          <button
            v-for="(r, i) in recentFiles.slice(0, 8)"
            :key="i"
            class="recent-card glass clickable"
            @click="openRecent(r)"
          >
            <span class="rc-name">{{ r.name }}</span>
            <span class="rc-format">{{ r.format }}</span>
            <span class="rc-size">{{ r.size[0] }}×{{ r.size[1] }}×{{ r.size[2] }}</span>
            <span class="rc-blocks">{{ r.blockCount.toLocaleString() }} {{ t("toolbox.schematicBlocks") }}</span>
          </button>
        </div>
      </div>
      <UiStatus v-else class="empty-hint" kind="empty" :text="t('toolbox.schematicEmpty')" />
    </div>

  </div>
</template>

<style scoped>
.schematic-view { display: flex; flex-direction: column; gap: 16px; height: 100%; min-height: 0; overflow: hidden; }

/* —— 参数栏 —— */

/* —— 通用按钮 —— */
/* 参数栏内的分组分隔（本地文件操作 | 拾木空间） */
.param-sep { width: 1px; align-self: stretch; background: var(--border); }
.link-btn { padding: 0; border: none; background: none; color: var(--text-3); font-size: var(--fs-xs); cursor: pointer; }
.link-btn:hover { color: var(--accent); }

/* —— 最近打开面板 —— */
.recent-panel { display: flex; flex-direction: column; gap: 2px; max-height: 360px; overflow-y: auto; }
.recent-head { display: flex; align-items: center; justify-content: space-between; font-size: var(--fs-xs); color: var(--text-3); padding-bottom: 6px; }
.recent-item { display: flex; flex-direction: column; gap: 2px; text-align: left; padding: 6px 8px; border: none; border-radius: var(--r-xs); background: transparent; cursor: pointer; color: var(--text-1); font: inherit; }
.recent-item:hover { background: var(--panel-hover); }
.rf-name { font-size: var(--fs-sm); }
.rf-meta { font-size: var(--fs-2xs); color: var(--text-3); }

/* —— 主预览区（flex 行：画布 + 右侧面板） —— */
.map-wrap { flex: 1; display: flex; gap: 0; border-radius: var(--r-md); overflow: hidden; min-height: 0; }
.canvas-area { flex: 1; position: relative; min-width: 0; overflow: hidden; }
.canvas-area canvas { width: 100%; height: 100%; display: block; }

/* —— 浮层面板共用 —— */
.map-progress,
.walk-hint,
.walk-status {
  border: 1px solid var(--border);
  background: var(--feat-solid);
  background: color-mix(in srgb, var(--feat-solid) 88%, transparent);
  backdrop-filter: blur(calc(var(--glass-blur, 8px) + 2px));
  -webkit-backdrop-filter: blur(calc(var(--glass-blur, 8px) + 2px));
}

/* —— 右侧控制+信息面板（同级） —— */
.map-side {
  flex: none;
  width: 248px;
  overflow-y: auto;
  padding: 12px;
  display: flex;
  flex-direction: column;
  gap: 9px;
  border-left: 1px solid var(--border);
  background: var(--feat-solid);
  background: color-mix(in srgb, var(--feat-solid) 92%, transparent);
}
.panel-title { margin: 0 0 4px; font-size: var(--fs-base); font-weight: 600; color: var(--text-1); }
.side-row { display: flex; gap: 8px; }
.layer-control { display: flex; flex-direction: column; gap: 4px; font-size: var(--fs-xs); color: var(--text-3); }
.layer-control input { width: 100%; }
.tiny { font-size: var(--fs-2xs); }
.layer-sep { height: 1px; background: var(--border); margin: 2px 0; }
.info-section { display: flex; flex-direction: column; gap: 8px; }
.info-item { display: flex; flex-direction: column; gap: 2px; }
.label { font-size: var(--fs-2xs); color: var(--text-3); }
.value { font-size: var(--fs-sm); font-weight: 500; }
.materials-section { display: flex; flex-direction: column; gap: 4px; }
.materials-btn { width: 100%; justify-content: center; }

/* —— 材料模态框 —— */
.materials-modal { max-width: 600px; }
.materials-modal-list { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: 6px; max-height: 60vh; overflow-y: auto; }
.materials-modal-item { display: flex; align-items: center; gap: 8px; padding: 6px 10px; border-radius: var(--r-xs); background: var(--bg-2); }
.mat-icon { border-radius: var(--r-xs); flex: none; }
.mat-icon-fallback { width: 24px; height: 24px; background: var(--w-08); border-radius: var(--r-xs); }
.mat-name { color: var(--text-2); font-size: var(--fs-xs); flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mat-count { color: var(--text-3); font-size: var(--fs-2xs); font-variant-numeric: tabular-nums; flex: none; }
.mono { font-variant-numeric: tabular-nums; }
.muted { color: var(--text-3); font-size: var(--fs-xs); }

/* —— 漫游提示 —— */
.walk-hint { position: absolute; top: 50%; left: 50%; transform: translate(-50%, -50%); padding: 12px 20px; border-radius: var(--r-md); color: rgba(255,255,255,0.85); font-size: var(--fs-xs); text-align: center; pointer-events: none; }
.walk-status { position: absolute; top: 12px; right: 12px; padding: 4px 10px; border-radius: var(--r-xs); color: rgba(255,255,255,0.85); font-size: var(--fs-2xs); pointer-events: none; }

/* —— 加载进度 —— */
.map-progress { position: absolute; bottom: 0; left: 0; right: 0; padding: 10px 16px; }
.progress-head { display: flex; justify-content: space-between; font-size: var(--fs-2xs); color: var(--text-2); margin-bottom: 6px; }
.progress-track { height: 4px; border-radius: var(--r-xs); background: var(--w-08); overflow: hidden; }
.progress-track i { display: block; height: 100%; border-radius: var(--r-xs); background: var(--accent); transition: width 0.15s ease; }
/* 还不知道总数（提取客户端资源阶段）：来回跑的不确定进度条 */
.progress-track.indeterminate i { width: 35%; animation: schem-indet 1.1s ease-in-out infinite; }
@keyframes schem-indet {
  0% { transform: translateX(-110%); }
  100% { transform: translateX(310%); }
}

/* —— 错误 —— */

/* —— 空状态 —— */
.empty-state { flex: 1; border-radius: var(--r-md); padding: 24px; display: flex; flex-direction: column; gap: 16px; overflow-y: auto; }
.empty-hint { display: flex; align-items: center; justify-content: center; flex: 1; }
.empty-hint p { margin: 0; font-size: var(--fs-base); color: var(--text-3); }
.recent-grid h3 { margin: 0 0 12px; font-size: var(--fs-md); font-weight: 600; }
.recent-cards { display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: 12px; }
.recent-card { display: flex; flex-direction: column; gap: var(--sp-1); padding: var(--sp-5); border-radius: var(--r-md); border: 1px solid var(--border); cursor: pointer; text-align: left; font: inherit; color: var(--text-1); transition: border-color var(--dur-sm) var(--ease-out), background var(--dur-sm) var(--ease-out); }
.recent-card:hover { border-color: var(--accent-45); background: var(--accent-soft); }
.rc-name { font-size: var(--fs-sm); font-weight: var(--fw-semi); }
.rc-format { font-size: var(--fs-2xs); color: var(--accent); }
.rc-size { font-size: var(--fs-xs); color: var(--text-2); }
.rc-blocks { font-size: var(--fs-2xs); color: var(--text-3); }

/* —— 添加到游戏：实例选择 —— */
.picker-row { display: flex; gap: 8px; align-items: center; }
.picker-row .n-select { flex: 1; min-width: 200px; }
</style>
