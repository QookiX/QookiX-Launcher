<script setup lang="ts">
/**
 * 实例详情 · 内容管理 tab（mods / resourcepacks / shaders 共用）。
 * 从 InstanceDetailView 拆出，自行负责：内容列表加载/识别、更新检查与应用、
 * 切换版本、启用/禁用、移除、导入本地、"在内容中心搜索"跳转。
 * 父组件通过 ref 调用 checkUpdates / importLocal / reload，
 * 并可读取 updatesCount / checkingUpdates 驱动 tab 栏按钮。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import { useRouter } from "vue-router";
import { NButton, NInput, NModal, useMessage } from "naive-ui";
import { useTauriListenerScope } from "../../composables/tauriListeners";
import { type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { convertFileSrc } from "@tauri-apps/api/core";
import { api } from "../../api";
import { useInstancesStore } from "../../stores/instances";
import {
  IconCheck,
  IconClose,
  IconDownload,
  IconFile,
  IconImage,
  IconPlus,
  IconRepeat,
  IconSearch,
  IconTrash,
} from "../icons";
import type {
  ContentItem,
  ContentSnapshotMeta,
  DependencyReport,
  MissingDependency,
  ProjectVersion,
  ResolvedMissingMod,
  UpdateInfo,
} from "../../types";

const { listen } = useTauriListenerScope();

const props = defineProps<{
  instanceId: string;
  /** 后端内容类型：mod / shader / resourcepack */
  kind: string;
}>();

const router = useRouter();
const { t } = useI18n();
const message = useMessage();
const instances = useInstancesStore();

function sourceLabel(s: string) {
  return s === "modrinth" ? "Modrinth" : s === "curseforge" ? "CurseForge" : s === "modpack" ? t("instanceContent.sourceModpack") : t("instanceContent.sourceManual");
}

function iconUrl(icon: string | null): string | null {
  if (!icon) return null;
  if (icon.startsWith("http://") || icon.startsWith("https://") || icon.startsWith("data:")) return icon;
  return convertFileSrc(icon);
}

const contentItems = ref<ContentItem[]>([]);
const iconErrors = ref(new Set<string>());
const updates = ref<Record<string, UpdateInfo>>({});
const checkingUpdates = ref(false);
const loadingContent = ref(false);

// 搜索过滤：匹配文件名 / 名称 / 中文名 / slug
const filterText = ref("");
const filteredItems = computed(() => {
  const q = filterText.value.trim().toLowerCase();
  if (!q) return contentItems.value;
  return contentItems.value.filter((it) => {
    const r = it.record;
    return (
      r.filename.toLowerCase().includes(q) ||
      (r.name ?? "").toLowerCase().includes(q) ||
      (r.cn_name ?? "").toLowerCase().includes(q) ||
      (r.slug ?? "").toLowerCase().includes(q)
    );
  });
});

let loadSeq = 0;
async function loadContent() {
  const seq = ++loadSeq;
  const { instanceId, kind } = props;
  loadingContent.value = true;
  try {
    let res = await api.listContent(instanceId, kind);
    if (seq !== loadSeq) return;
    if (res.needsReconciliation) {
      try {
        const warnings = await api.reconcileContent(instanceId, kind);
        if (seq !== loadSeq) return;
        res = await api.listContent(instanceId, kind);
        res.warnings.push(...warnings.filter((warning) => !res.warnings.includes(warning)));
      } catch (error) {
        if (seq === loadSeq) message.error(String(error));
      }
    }
    if (seq !== loadSeq) return;
    contentItems.value = res.items;
    if (res.warnings.length) message.warning(res.warnings[0]);
    void api.identifyContent(instanceId, kind).catch((error) => {
      if (seq === loadSeq) console.warn("Failed to identify installed content:", error);
    });
  } catch (e) {
    if (seq !== loadSeq) return;
    message.error(String(e));
  } finally {
    if (seq === loadSeq) loadingContent.value = false;
  }
}

async function checkUpdates() {
  checkingUpdates.value = true;
  try {
    const list = await api.checkUpdates(props.instanceId, props.kind);
    const map: Record<string, UpdateInfo> = {};
    for (const u of list) map[u.filename] = u;
    updates.value = map;
    if (!list.length) message.success(t("instanceContent.allUpToDate"));
    else message.info(t("instanceContent.foundUpdates", { count: list.length }));
  } catch (e) {
    message.error(String(e));
  } finally {
    checkingUpdates.value = false;
  }
}

async function applyUpdate(u: UpdateInfo) {
  try {
    await api.applyUpdate(props.instanceId, props.kind, u.filename, u.provider, u.projectId, u.latestVersionId);
    message.success(t("instanceContent.addedToQueue", { name: u.projectTitle ?? u.filename }));
    const next = { ...updates.value };
    delete next[u.filename];
    updates.value = next;
  } catch (e) {
    message.error(String(e));
  }
}

const updatingAll = ref(false);
const snapshots = ref<ContentSnapshotMeta[]>([]);
const snapshotsCount = computed(() => snapshots.value.length);
const snapshotShow = ref(false);
const rollingBackId = ref<string | null>(null);

async function loadSnapshots() {
  try {
    snapshots.value = await api.listContentSnapshots(props.instanceId, props.kind);
  } catch {
    snapshots.value = [];
  }
}

function openSnapshots() {
  void loadSnapshots();
  snapshotShow.value = true;
}

async function rollbackSnapshot(id: string) {
  if (rollingBackId.value) return;
  rollingBackId.value = id;
  try {
    const res = await api.rollbackContentSnapshot(props.instanceId, props.kind, id);
    message.success(t("instanceContent.rollbackSuccess", { count: res.restored_count }));
    await Promise.all([loadContent(), loadSnapshots(), instances.load()]);
    if (!snapshots.value.length) snapshotShow.value = false;
  } catch (e) {
    message.error(String(e));
  } finally {
    rollingBackId.value = null;
  }
}

async function removeSnapshot(id: string) {
  try {
    await api.deleteContentSnapshot(props.instanceId, props.kind, id);
    message.success(t("instanceContent.snapshotDeleted"));
    await loadSnapshots();
  } catch (e) {
    message.error(String(e));
  }
}
async function updateAll() {
  const list = Object.values(updates.value);
  if (!list.length) return;
  updatingAll.value = true;
  try {
    try {
      await api.createContentSnapshot(
        props.instanceId,
        props.kind,
        list.map((u) => u.filename),
      );
      message.info(t("instanceContent.snapshotCreated", { count: list.length }));
      void loadSnapshots();
    } catch (e) {
      message.warning(String(e));
    }
    for (const u of list) await applyUpdate(u);
    message.success(t("instanceContent.allAddedToQueue", { count: list.length }));
  } finally {
    updatingAll.value = false;
  }
}

// ---- 依赖体检 ----
const depReport = ref<DependencyReport | null>(null);
const checkingDeps = ref(false);
const resolvingDeps = ref(false);
const depShow = ref(false);
const depResolved = ref<Record<string, ResolvedMissingMod | null>>({});
const installingDeps = ref<string[]>([]);

async function runDepCheck() {
  checkingDeps.value = true;
  try {
    const report = await api.checkDependencies(props.instanceId);
    depReport.value = report;
    depResolved.value = {};
    // versionMismatch 也算问题：文件齐了但版本不对，启动照样崩在 mixin
    if (!report.missing.length && !report.duplicates.length && !report.versionMismatch.length) {
      message.success(t("instanceContent.depCheckPassed", { count: report.checkedMods }));
    } else {
      depShow.value = true;
      if (report.missing.length) void resolveMissing(report.missing.map((m) => m.modId));
    }
  } catch (e) {
    message.error(String(e));
  } finally {
    checkingDeps.value = false;
  }
}

async function resolveMissing(modIds: string[]) {
  resolvingDeps.value = true;
  try {
    const list = await api.resolveMissingMods(props.instanceId, modIds);
    const map: Record<string, ResolvedMissingMod | null> = {};
    for (const r of list) map[r.modId] = r.projectId ? r : null;
    depResolved.value = map;
  } catch {
    // 解析失败只影响“一键安装”按钮，不影响体检结果展示
    depResolved.value = {};
  } finally {
    resolvingDeps.value = false;
  }
}

async function installMissing(dep: MissingDependency) {
  const r = depResolved.value[dep.modId];
  if (!r?.projectId || !r.latestVersionId) return;
  installingDeps.value = [...installingDeps.value, dep.modId];
  try {
    await api.installContent(props.instanceId, r.provider, r.projectId, r.latestVersionId, props.kind);
    message.success(t("instanceContent.addedToQueue", { name: r.title || dep.modId }));
    if (depReport.value) {
      depReport.value = {
        ...depReport.value,
        missing: depReport.value.missing.filter((m) => m.modId !== dep.modId),
      };
    }
    loadContent();
  } catch (e) {
    message.error(String(e));
  } finally {
    installingDeps.value = installingDeps.value.filter((x) => x !== dep.modId);
  }
}

function searchMissing(dep: MissingDependency) {
  depShow.value = false;
  router.push({ name: "browse", query: { q: dep.modId } });
}

// ---- 确认弹窗（本组件内的移除操作使用） ----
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

function removeContent(item: ContentItem) {
  confirmState.value = {
    title: t("instanceContent.removeTitle"),
    content: t("instanceContent.removeConfirm", { name: item.record.filename }),
    positiveText: t("instanceContent.remove"),
    onOk: async () => {
      try {
        await api.uninstallContent(props.instanceId, props.kind, item.record.filename);
        message.success(t("instanceContent.removed"));
        await loadContent();
      } catch (e) {
        message.error(String(e));
      }
    },
  };
}

async function importLocal() {
  const kind = props.kind;
  const filter = kind === "mod" ? [{ name: t("instanceContent.jarFiles"), extensions: ["jar"] }] : [{ name: t("instanceContent.zipFiles"), extensions: ["zip"] }];
  const file = await open({ multiple: false, filters: filter });
  if (!file) return;
  try {
    await api.importLocalFile(props.instanceId, kind, file as string);
    message.success(t("instanceContent.imported"));
    await loadContent();
  } catch (e) {
    message.error(String(e));
  }
}

async function toggleContent(item: ContentItem) {
  try {
    await api.toggleContentEnabled(props.instanceId, props.kind, item.record.filename, !item.record.enabled);
    item.record.enabled = !item.record.enabled;
    message.success(item.record.enabled ? t("instanceContent.enabled") : t("instanceContent.disabled"));
  } catch (e) {
    message.error(String(e));
  }
}

// ---- 切换版本 ----
const switchState = ref<{
  show: boolean;
  loading: boolean;
  item: ContentItem | null;
  versions: ProjectVersion[];
  selected: string | null;
  provider: string;
  projectId: string;
}>({
  show: false,
  loading: false,
  item: null,
  versions: [],
  selected: null,
  provider: "",
  projectId: "",
});

function fmtIsoDate(s: string) {
  return s ? s.slice(0, 10) : "";
}

function modSearchTerm(item: ContentItem): string {
  const rec = item.record;
  // 优先用 slug 检索：内容中心按 slug 精确匹配，命中率最高
  if (rec.slug) return rec.slug as string;
  // 其次用项目标题（远程模组）
  if (rec.name && rec.name !== rec.filename) return rec.name;
  // 本地文件回退到文件名
  const base = rec.filename.replace(/\.(jar|zip|litemod|disabled)$/i, "");
  const loaders = ["fabric", "forge", "neoforge", "quilt", "rift", "optifine", "vanilla"];
  const parts = base
    .split(/[-_]/)
    .filter((p) => p && !loaders.includes(p.toLowerCase()) && !/\d/.test(p));
  return parts.length ? parts.join("-") : base;
}

/** 构建搜索跳转参数：带上来源 provider，让内容中心直接定位到对应平台 */
function buildModSearchQuery(item: ContentItem) {
  const q = modSearchTerm(item);
  const source = item.record.source;
  const provider = source === "modrinth" || source === "curseforge" ? source : null;
  return provider ? { q, provider } : { q };
}

async function openSwitchVersion(item: ContentItem) {
  const src = item.record.source;
  if (src !== "modrinth" && src !== "curseforge") {
    message.info(t("instanceContent.cannotSwitchManual"));
    return;
  }
  const pid = item.record.project_id;
  if (!pid) {
    message.info(t("instanceContent.cannotSwitchNoProject"));
    return;
  }
  const inst = instances.get(props.instanceId);
  const mc = inst?.mc_version ?? "";
  const ld = inst && inst.loader !== "vanilla" ? inst.loader : "";
  switchState.value = {
    show: true,
    loading: true,
    item,
    versions: [],
    selected: null,
    provider: src,
    projectId: pid,
  };
  try {
    const res = await api.projectVersions(src, pid, mc, ld, 0, false);
    switchState.value.versions = res.versions;
    const cur = res.versions.find((v) => v.id === item.record.version_id);
    switchState.value.selected = cur?.id ?? res.versions[0]?.id ?? null;
  } catch (e) {
    message.error(String(e));
  } finally {
    switchState.value.loading = false;
  }
}

async function doSwitchVersion() {
  const s = switchState.value;
  if (!s.item || !s.selected) {
    message.warning(t("instanceContent.selectVersion"));
    return;
  }
  if (s.selected === s.item.record.version_id) {
    message.info(t("instanceContent.currentVersionSelected"));
    switchState.value.show = false;
    return;
  }
  try {
    await api.applyUpdate(props.instanceId, props.kind, s.item.record.filename, s.provider, s.projectId, s.selected);
    message.success(t("instanceContent.switchAddedToQueue"));
    switchState.value.show = false;
    await loadContent();
  } catch (e) {
    message.error(String(e));
  }
}

// 点击遮罩关闭弹窗（document 委托兜底，naive-ui mask 机制在此环境不可靠）
const switchCardRef = ref<HTMLElement | null>(null);
const confirmCardRef = ref<HTMLElement | null>(null);
function onDocMouseDown(e: MouseEvent) {
  const t = e.target as Element | null;
  if (!t) return;
  if (t.closest(".v-binder-follower-container, .n-base-select-menu, .n-popover, .n-dropdown")) return;
  if (switchState.value.show && switchCardRef.value && !switchCardRef.value.contains(t)) {
    switchState.value.show = false;
    return;
  }
  if (confirmState.value && confirmCardRef.value && !confirmCardRef.value.contains(t)) {
    confirmState.value = null;
  }
}

let unlistenUpdate: UnlistenFn | null = null;
let unlistenIdentify: UnlistenFn | null = null;
onMounted(async () => {
  void loadSnapshots();
  document.addEventListener("mousedown", onDocMouseDown);
  await loadContent();
  try {
    unlistenUpdate = await listen<{ filename: string; ok: boolean; error?: string }>(
      "content://update-finished",
      (ev) => {
        const p = ev.payload;
        if (p.ok) {
          message.success(t("instanceContent.updated", { name: updates.value[p.filename]?.projectTitle ?? p.filename }));
        } else {
          message.error(p.error ? t("instanceContent.updateFailedWithError", { name: p.filename, error: p.error }) : t("instanceContent.updateFailed", { name: p.filename }));
        }
        loadContent();
      }
    );
  } catch {
    /* 事件监听不可用不影响主流程 */
  }
  try {
    unlistenIdentify = await listen<{
      instanceId: string; kind: string; filename: string;
      source: string; projectId: string; versionId: string;
      slug: string | null; name: string | null; description: string | null;
      icon: string | null; authors: string[] | null;
    }>("content::identified", (ev) => {
      const p = ev.payload;
      if (p.instanceId !== props.instanceId || p.kind !== props.kind) return;
      const idx = contentItems.value.findIndex((it) => it.record.filename === p.filename);
      if (idx < 0) return;
      const rec = contentItems.value[idx].record;
      rec.source = p.source;
      rec.project_id = p.projectId;
      rec.version_id = p.versionId;
      rec.slug = p.slug;
      if (p.name) rec.name = p.name;
      if (p.description) rec.description = p.description;
      if (p.icon) {
        rec.icon = p.icon;
        iconErrors.value.delete(p.filename);
      }
      if (p.authors) rec.authors = p.authors;
    });
  } catch {
    /* ignore */
  }
});
onBeforeUnmount(() => {
  document.removeEventListener("mousedown", onDocMouseDown);
  unlistenUpdate?.();
  unlistenUpdate = null;
  unlistenIdentify?.();
  unlistenIdentify = null;
});

// 实例安装完成后 / 实例对象刷新后重新加载内容列表
watch(
  () => instances.get(props.instanceId)?.installed,
  () => loadContent()
);
watch(
  () => instances.get(props.instanceId),
  () => loadContent()
);
watch(() => props.kind, () => { loadContent(); void loadSnapshots(); });

const updatesCount = computed(() => Object.keys(updates.value).length);

defineExpose({
  reload: loadContent,
  checkUpdates,
  importLocal,
  updatesCount,
  checkingUpdates,
  runDepCheck,
  checkingDeps,
  updateAll,
  updatingAll,
  snapshotsCount,
  openSnapshots,
});
</script>

<template>
  <div>
    <!-- 依赖体检结果 -->
    <NModal v-model:show="depShow">
      <div class="dep-dialog glass">
        <div class="dep-head">
          <h4>{{ t("instanceContent.depCheckTitle") }}</h4>
          <button class="x" :title="t('instanceContent.close')" @click="depShow = false"><IconClose /></button>
        </div>
        <p class="dep-sub">
          {{ t("instanceContent.depChecked", { count: depReport?.checkedMods ?? 0 }) }}
          <span v-if="depReport?.unreadable">{{ t("instanceContent.depUnreadable", { count: depReport.unreadable }) }}</span>
          <span v-if="resolvingDeps">{{ t("instanceContent.resolvingMissing") }}</span>
        </p>

        <div v-if="depReport?.duplicates.length" class="dep-section">
          <h5>{{ t("instanceContent.duplicateModIds") }}</h5>
          <div v-for="d in depReport.duplicates" :key="d.modId" class="dep-row">
            <div class="dep-info">
              <code class="dep-id">{{ d.modId }}</code>
              <div class="dep-by">{{ d.files.join(t("instanceContent.listSeparator")) }}</div>
            </div>
            <span class="dep-tag">{{ t("instanceContent.duplicateHint") }}</span>
          </div>
        </div>

        <div v-if="depReport?.missing.length" class="dep-section">
          <h5>{{ t("instanceContent.missingDeps") }}</h5>
          <div v-for="m in depReport.missing" :key="m.modId" class="dep-row">
            <div class="dep-info">
              <code class="dep-id">{{ m.modId }}</code>
              <span v-if="m.requirement && m.requirement !== '*'" class="dep-req">{{ m.requirement }}</span>
              <div v-if="m.disabledFile" class="dep-disabled">{{ t("instanceContent.hasDisabledFile", { name: m.disabledFile }) }}</div>
              <div class="dep-by">{{ t("instanceContent.requiredBy", { names: m.requiredBy.join(t("instanceContent.listSeparator")) }) }}</div>
            </div>
            <div class="dep-actions">
              <template v-if="depResolved[m.modId]">
                <span class="dep-title text-ellipsis">{{ depResolved[m.modId]!.title }}</span>
                <button class="qx-btn qx-btn--primary" :disabled="installingDeps.includes(m.modId)" @click="installMissing(m)">
                  {{ installingDeps.includes(m.modId) ? t("instanceContent.installing") : t("instanceContent.install") }}
                </button>
              </template>
              <button v-else class="qx-btn" @click="searchMissing(m)">{{ t("instanceContent.searchInCenter") }}</button>
            </div>
          </div>
        </div>

        <div v-if="depReport?.versionMismatch?.length" class="dep-section">
          <h5>{{ t("instanceContent.versionMismatch") }}</h5>
          <p class="dep-by">{{ t("instanceContent.versionMismatchHint") }}</p>
          <div v-for="v in depReport.versionMismatch" :key="`${v.modId}|${v.requiredBy}`" class="dep-row">
            <div class="dep-info">
              <code class="dep-id">{{ v.modId }}</code>
              <span class="dep-req">{{ v.requirement }}</span>
              <div class="dep-by">
                {{ t("instanceContent.versionMismatchRow", { modId: v.modId, have: v.have, requiredBy: v.requiredBy, requirement: v.requirement }) }}
              </div>
            </div>
          </div>
        </div>

        <div
          v-if="depReport && !depReport.missing.length && !depReport.duplicates.length && !depReport.versionMismatch?.length"
          class="dep-ok"
        >
          <IconCheck /> {{ t("instanceContent.depsAllGood") }}
        </div>
      </div>
    </NModal>

    <!-- 搜索过滤：仅在列表非空时显示 -->
    <NModal v-model:show="snapshotShow">
      <div class="dep-dialog glass">
        <div class="dep-head">
          <h4>{{ t("instanceContent.snapshotTitle") }}</h4>
          <button class="x" :title="t('instanceContent.close')" @click="snapshotShow = false"><IconClose /></button>
        </div>
        <p class="dep-sub">{{ t("instanceContent.snapshotDesc") }}</p>

        <div v-if="!snapshots.length" class="dep-sub">{{ t("instanceContent.snapshotEmpty") }}</div>
        <div v-else class="dep-section">
          <div v-for="snap in snapshots" :key="snap.id" class="dep-row">
            <div class="dep-info">
              <div class="dep-id">{{ new Date(snap.created_at * 1000).toLocaleString() }}</div>
              <div class="dep-by">
                {{ t("instanceContent.snapshotItemCount", { count: snap.count }) }}：
                {{ snap.items.slice(0, 4).map((it) => it.version ? `${it.name} (${it.version})` : it.name).join(t("instanceContent.listSeparator")) }}{{ snap.items.length > 4 ? "…" : "" }}
              </div>
            </div>
            <div class="dep-actions">
              <button
                class="qx-btn qx-btn--primary"
                :disabled="rollingBackId !== null"
                @click="rollbackSnapshot(snap.id)"
              >
                {{ rollingBackId === snap.id ? t("instanceContent.rollingBack") : t("instanceContent.rollback") }}
              </button>
              <button
                class="icon-btn danger"
                :title="t('instanceContent.deleteSnapshot')"
                :disabled="rollingBackId !== null"
                @click="removeSnapshot(snap.id)"
              >
                <IconTrash />
              </button>
            </div>
          </div>
        </div>
      </div>
    </NModal>
    <NInput
      v-if="contentItems.length > 3"
      v-model:value="filterText"
      class="filter-input"
      :placeholder="t('instanceContent.searchPlaceholder', { count: contentItems.length })"
      clearable
    >
      <template #prefix><IconSearch /></template>
    </NInput>
    <div v-if="!loadingContent && !filteredItems.length" class="qx-empty glass">
      <template v-if="contentItems.length">
        <p>{{ t("instanceContent.noMatch", { keyword: filterText }) }}</p>
        <button class="qx-btn" @click="filterText = ''">{{ t("instanceContent.clearSearch") }}</button>
      </template>
      <template v-else>
        <p>{{ t("instanceContent.emptyList") }}</p>
        <div class="empty-actions">
          <button class="qx-btn" @click="importLocal"><IconPlus /> {{ t("instanceContent.importLocal") }}</button>
          <button class="qx-btn" @click="router.push('/browse')">{{ t("instanceContent.installFromCenter") }}</button>
        </div>
      </template>
    </div>
    <div v-else class="content-list glass">
      <div v-for="item in filteredItems" :key="item.record.filename" class="c-row">
        <div class="c-icon">
          <img
            v-if="item.record.icon && !iconErrors.has(item.record.filename)"
            :src="iconUrl(item.record.icon) ?? ''"
            class="c-thumb"
            alt=""
            loading="lazy"
            @error="iconErrors.add(item.record.filename)"
          />
          <IconFile v-else-if="item.record.filename.endsWith('.jar')" />
          <IconImage v-else />
        </div>
        <div class="c-info">
          <div class="c-name text-ellipsis">
            {{ item.record.cn_name ?? item.record.name ?? item.record.filename }}
            <span v-if="item.record.cn_name && item.record.name" class="c-en">{{ item.record.name }}</span>
          </div>
          <div v-if="(item.record.name && item.record.name !== item.record.filename) || item.record.cn_name" class="c-file text-ellipsis">{{ item.record.filename }}</div>
          <div class="c-meta">
            <span v-if="item.record.source !== 'manual'" class="src" :class="item.record.source">{{ sourceLabel(item.record.source) }}</span>
            <span v-if="item.record.version" class="ver">{{ item.record.version }}</span>
            <span v-if="item.record.authors && item.record.authors.length" class="author">{{ t("instanceContent.authors", { names: item.record.authors.join(t("instanceContent.listSeparator")) }) }}</span>
            <span v-if="!item.exists" class="missing">{{ t("instanceContent.fileMissing") }}</span>
          </div>
        </div>
        <div class="c-actions">
          <button
            v-if="updates[item.record.filename]"
            class="icon-btn ok"
            :title="t('instanceContent.updateTo', { version: updates[item.record.filename].latestVersion })"
            @click="applyUpdate(updates[item.record.filename])"
          >
            <IconDownload />
          </button>
          <button
            v-if="(item.record.source === 'modrinth' || item.record.source === 'curseforge') && item.record.project_id"
            class="icon-btn"
            :title="t('instanceContent.switchVersion')"
            @click="openSwitchVersion(item)"
          >
            <IconRepeat />
          </button>
          <button
            class="icon-btn"
            :title="t('instanceContent.searchInCenter')"
            @click="router.push({ name: 'browse', query: buildModSearchQuery(item) })"
          >
            <IconSearch />
          </button>
          <button
            v-if="item.record.enabled"
            class="icon-btn warn"
            :title="t('instanceContent.disable')"
            @click="toggleContent(item)"
          >
            <IconClose />
          </button>
          <button
            v-else
            class="icon-btn ok"
            :title="t('instanceContent.enable')"
            @click="toggleContent(item)"
          >
            <IconCheck />
          </button>
          <button class="icon-btn danger" :title="t('instanceContent.remove')" @click="removeContent(item)">
            <IconTrash />
          </button>
        </div>
      </div>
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
          <n-button @click="confirmState = null">{{ t("instanceContent.cancel") }}</n-button>
          <n-button type="error" :loading="confirmLoading" @click="handleConfirm">{{ confirmState.positiveText }}</n-button>
        </div>
      </div>
    </n-modal>

    <!-- switch version -->
    <n-modal
      v-model:show="switchState.show"
      preset="card"
      :title="t('instanceContent.switchVersionTitle', { name: switchState.item?.record.name ?? switchState.item?.record.filename ?? '' })"
      style="width: 560px; max-width: 94vw"
      :mask-closable="true"
      :close-on-esc="true"
      @mask-click="switchState.show = false"
    >
      <div ref="switchCardRef" class="sv-body">
        <div v-if="switchState.loading" class="center">{{ t("instanceContent.loading") }}</div>
        <div v-else-if="!switchState.versions.length" class="center">{{ t("instanceContent.noVersions") }}</div>
        <div v-else class="sv-list">
          <button
            v-for="v in switchState.versions"
            :key="v.id"
            class="sv-item"
            :class="{ active: switchState.selected === v.id }"
            @click="switchState.selected = v.id"
          >
            <span class="sv-num">{{ v.version_number ?? v.name }}</span>
            <span v-if="v.date_published" class="sv-date">{{ fmtIsoDate(v.date_published) }}</span>
          </button>
        </div>
        <div class="sv-actions">
          <n-button size="small" @click="switchState.show = false">{{ t("instanceContent.cancel") }}</n-button>
          <n-button
            size="small"
            type="primary"
            :disabled="!switchState.selected || switchState.loading"
            @click="doSwitchVersion"
          >
            {{ t("instanceContent.switch") }}
          </n-button>
        </div>
      </div>
    </n-modal>
  </div>
</template>

<style scoped>
.filter-input { margin-bottom: var(--sp-4); }
.content-list {
  padding: 18px;
}
.c-row {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 10px 8px;
  border-bottom: 1px solid var(--border);
}
.c-row:last-child {
  border-bottom: none;
}
.c-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}
.c-icon {
  width: 34px;
  height: 34px;
  border-radius: var(--r-sm);
  background: var(--w-05);
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-3);
  font-size: 16px;
  flex-shrink: 0;
  overflow: hidden;
}
.c-thumb {
  width: 100%;
  height: 100%;
  object-fit: cover;
  image-rendering: pixelated;
}
.c-info {
  flex: 1;
  min-width: 0;
}
.c-name {
  font-size: var(--fs-sm);
  font-weight: 600;
  margin-bottom: 3px;
}
.c-en {
  font-size: var(--fs-2xs);
  font-weight: 400;
  color: var(--text-3);
  margin-left: 6px;
}
.c-file {
  font-size: var(--fs-2xs);
  color: var(--text-3);
  margin-bottom: 3px;
}
.c-meta {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: var(--fs-2xs);
}
.src {
  padding: 1px 7px;
  border-radius: var(--r-xs);
  font-weight: 600;
}
.src.modrinth {
  background: var(--info-15);
  color: var(--text-2);
}
.src.curseforge {
  background: rgba(240, 101, 67, 0.15);
  color: var(--text-2);
}
.src.manual {
  background: var(--w-08);
  color: var(--text-3);
}
.src.modpack {
  background: rgba(150, 181, 225, 0.18);
  color: var(--text-2);
}
.ver {
  color: var(--text-3);
}
.author {
  color: var(--text-3);
  opacity: 0.85;
}
.missing {
  color: var(--danger);
  font-weight: 600;
}
.icon-btn {
  width: 30px;
  height: 30px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border);
  background: transparent;
  color: var(--text-2);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  font-size: var(--fs-sm);
  transition: all 0.12s;
}
.icon-btn.danger:hover {
  color: var(--danger);
  border-color: var(--danger-50);
}
.icon-btn.warn {
  color: var(--danger);
  border-color: var(--danger-35);
}
.icon-btn.warn:hover {
  background: rgba(229, 83, 75, 0.15);
  border-color: var(--danger);
}
.icon-btn.ok {
  color: var(--success);
  border-color: rgba(78, 201, 160, 0.35);
}
.icon-btn.ok:hover {
  background: rgba(78, 201, 160, 0.15);
  border-color: var(--success);
}
.center {
  padding: 60px;
  text-align: center;
  color: var(--text-3);
}
.empty-actions {
  display: flex;
  gap: 10px;
}
.sv-body {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.sv-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 320px;
  overflow-y: auto;
}
.sv-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  border: 1px solid var(--border);
  background: var(--w-04);
  color: var(--text-2);
  border-radius: var(--r-sm);
  padding: 8px 14px;
  font-size: var(--fs-sm);
  cursor: pointer;
  font-family: inherit;
  transition: all 0.12s;
}
.sv-item:hover {
  background: var(--w-08);
}
.sv-item.active {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--accent-soft);
}
.sv-num {
  font-weight: 600;
}
.sv-date {
  font-size: var(--fs-2xs);
  color: var(--text-3);
}
.sv-actions {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
}

/* ---- 模组工具栏 / 依赖体检 ---- */

.dep-dialog {
  width: 640px;
  max-width: 94vw;
  max-height: 76vh;
  overflow: auto;
  padding: 18px 20px;
}
.dep-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.dep-head h4 {
  margin: 0;
}
.dep-head .x {
  background: none;
  border: none;
  color: var(--text-3);
  cursor: pointer;
  padding: 4px;
  border-radius: var(--r-sm);
}
.dep-head .x:hover {
  background: var(--w-06);
  color: var(--text-1);
}
.dep-sub {
  margin: 6px 0 14px;
  color: var(--text-3);
  font-size: var(--fs-xs);
}
.dep-section {
  margin-bottom: 16px;
}
.dep-section h5 {
  margin: 0 0 8px;
  font-size: var(--fs-sm);
  color: var(--text-2);
}
.dep-row {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  padding: 9px 12px;
  border: 1px solid var(--w-08);
  border-radius: var(--r-md);
  margin-bottom: 8px;
}
.dep-info {
  min-width: 0;
}
.dep-id {
  font-family: "Cascadia Code", Consolas, "Courier New", monospace;
  font-size: var(--fs-sm);
  color: var(--text-1);
}
.dep-req {
  margin-left: 8px;
  font-size: var(--fs-xs);
  color: var(--text-3);
  font-family: "Cascadia Code", Consolas, monospace;
}
.dep-by {
  margin-top: 4px;
  font-size: var(--fs-xs);
  color: var(--text-3);
}
.dep-disabled {
  margin-top: 4px;
  font-size: var(--fs-xs);
  color: var(--warn);
}
.dep-tag {
  flex-shrink: 0;
  font-size: var(--fs-xs);
  color: var(--text-3);
}
.dep-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-shrink: 0;
}
.dep-title {
  max-width: 160px;
  font-size: var(--fs-xs);
  color: var(--text-2);
}
.dep-ok {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 16px 0 6px;
  color: var(--success);
  font-size: var(--fs-base);
}
</style>
