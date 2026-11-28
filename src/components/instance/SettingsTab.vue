<script setup lang="ts">
/**
 * 实例详情 · 设置 tab。
 * 从 InstanceDetailView 拆出，自行负责：Java 运行时选择/自动下载、内存分配
 * （全局/自动/自定义三模式 + 内存仪表）、实例别名、JVM/游戏参数、账号覆盖、
 * 分辨率、实例图标，以及 edit 草稿的防抖自动保存。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useI18n } from "vue-i18n";
import { NSelect, NSlider, NSwitch, useMessage } from "naive-ui";
import { open } from "@tauri-apps/plugin-dialog";
import { api } from "../../api";
import { useInstancesStore } from "../../stores/instances";
import { useAccountsStore } from "../../stores/accounts";
import { useSettingsStore } from "../../stores/settings";
import { useMemoryInfo } from "../../composables/useMemoryInfo";
import { fmtMem } from "../../utils/format";
import AppIcon from "../AppIcon.vue";
import IconPickerDialog from "../IconPickerDialog.vue";
import { IconDownload } from "../icons";

const props = defineProps<{ instanceId: string }>();

const { t } = useI18n();
const instances = useInstancesStore();
const accounts = useAccountsStore();
const settingsStore = useSettingsStore();
const message = useMessage();
const instance = computed(() => instances.get(props.instanceId));

const javaCandidates = ref<{ path: string; version: string; major: number; vendor: string; arch: string }[]>([]);
const requiredJava = ref<number | null>(null);
const needDownload = ref(false);
const downloadingJava = ref(false);
const autoSelecting = ref(false);
const showIconPicker = ref(false);
const edit = ref({
  icon: "",
  max_memory_mb: 4096,
  memory_mode: "global" as "global" | "auto" | "custom",
  jvm_args: "",
  game_args: "",
  java_path: "",
  account_id: "",
  resolution_w: "",
  resolution_h: "",
  auto_backup_on_exit: false,
});
// 别名不进自动保存的 edit 对象：每敲一个字符触发一次 patch + 列表重载
// 会非常卡。改为独立草稿 + 显式保存按钮。
const aliasDraft = ref("");
const savingAlias = ref(false);

const { memTotal, memUsed, memAvailable, startPolling, stopPolling } = useMemoryInfo();

// The custom slider max is capped at the currently available (free) memory,
// so the game allocation can never exceed the remaining space (fallback 16 GB).
const sliderMax = computed(() => {
  if (!memAvailable.value) return 16384;
  return Math.max(1024, memAvailable.value);
});

const globalMemoryMode = computed(() => settingsStore.settings?.memory_mode ?? "custom");
const globalMemory = computed(() => {
  if (globalMemoryMode.value === "auto") return autoMemory.value;
  return settingsStore.settings?.max_memory_mb ?? 4096;
});

const autoMemory = computed(() => {
  const modCount = instance.value?.mods?.length ?? 0;
  // Base: 40% of available (min 2048 MB), +512 MB per 100 mods (cap +4 GB)
  let rec = Math.max(2048, Math.floor(memAvailable.value * 40 / 100)) + Math.min(4096, Math.floor(modCount * 512 / 100));
  // Cap at 75% of available memory, leave room for OS
  const cap = Math.max(512, Math.floor(memAvailable.value * 3 / 4));
  rec = Math.min(rec, cap, 8192);
  return Math.max(rec, 512);
});

const effectiveMemory = computed(() => {
  if (edit.value.memory_mode === "auto") return autoMemory.value;
  if (edit.value.memory_mode === "global") return globalMemory.value;
  return edit.value.max_memory_mb;
});

const usedPercent = computed(() => {
  if (!memTotal.value) return 0;
  return Math.min(100, Math.round((memUsed.value / memTotal.value) * 100));
});
const allocPercent = computed(() => {
  if (!memTotal.value) return 0;
  return Math.min(100, Math.round((effectiveMemory.value / memTotal.value) * 100));
});
// The allocated segment sits right after the used segment so both colors are always visible.
const allocStart = computed(() => usedPercent.value);
const allocWidth = computed(() =>
  Math.max(0, Math.min(allocPercent.value, 100 - usedPercent.value))
);

let skipNextEditSync = false;
watch(
  () => instance.value,
  (i) => {
    if (!i) return;
    if (skipNextEditSync) {
      skipNextEditSync = false;
      return;
    }
    edit.value = {
      icon: i.icon ?? "",
      max_memory_mb: i.max_memory_mb ?? 4096,
      memory_mode: (i.memory_mode as "global" | "auto" | "custom") ?? "global",
      jvm_args: i.jvm_args ?? "",
      game_args: i.game_args ?? "",
      java_path: i.java_path ?? "",
      account_id: i.account_id ?? "",
      resolution_w: i.resolution?.[0]?.toString() ?? "",
      resolution_h: i.resolution?.[1]?.toString() ?? "",
      auto_backup_on_exit: i.auto_backup_on_exit ?? false,
    };
    aliasDraft.value = i.alias ?? "";
  },
  { immediate: true }
);

async function detectJava() {
  try {
    const [cands, rec] = await Promise.all([
      useSettingsStore().loadJava(),
      api.recommendJava(props.instanceId),
    ]);
    javaCandidates.value = cands;
    requiredJava.value = rec.required;
    needDownload.value = rec.needDownload;
  } catch (e) {
    message.error(String(e));
  }
}

/** Auto-pick a suitable Java for this instance (downloads it if missing). */
async function autoSelectJava() {
  autoSelecting.value = true;
  try {
    const rec = await api.recommendJava(props.instanceId);
    requiredJava.value = rec.required;
    if (rec.java && rec.java.major >= rec.required) {
      edit.value.java_path = rec.java.path;
      message.success(t("instanceSettings.javaSelected", { version: rec.java.version }));
    } else if (rec.needDownload) {
      await downloadJava(rec.required);
    } else {
      message.info(t("instanceSettings.javaNotFound"));
    }
  } catch (e) {
    message.error(String(e));
  } finally {
    autoSelecting.value = false;
  }
}

async function downloadJava(major: number) {
  downloadingJava.value = true;
  try {
    const info = await api.downloadJava(major);
    message.success(t("instanceSettings.javaDownloaded", { major, version: info.version }));
    javaCandidates.value = await useSettingsStore().loadJava(true);
    edit.value.java_path = info.path;
    await detectJava();
  } catch (e) {
    message.error(String(e));
  } finally {
    downloadingJava.value = false;
  }
}

async function pickJava() {
  const file = await open({
    multiple: false,
    filters: [{ name: t("instanceSettings.javaExecutable"), extensions: ["exe"] }],
    directory: false,
  });
  if (file) edit.value.java_path = file as string;
}

async function saveSettings() {
  try {
    const mem =
      edit.value.memory_mode === "custom"
        ? Math.min(edit.value.max_memory_mb, sliderMax.value)
        : 0;
    skipNextEditSync = true;
    await instances.patch({
      id: props.instanceId,
      icon: edit.value.icon,
      max_memory_mb: mem,
      memory_mode: edit.value.memory_mode,
      jvm_args: edit.value.jvm_args,
      game_args: edit.value.game_args,
      java_path: edit.value.java_path,
      account_id: edit.value.account_id,
      resolution:
        edit.value.resolution_w && edit.value.resolution_h
          ? [Number(edit.value.resolution_w), Number(edit.value.resolution_h)]
          : null,
      auto_backup_on_exit: edit.value.auto_backup_on_exit,
    });
  } catch (e) {
    message.error(String(e));
  }
}

/** 显式保存实例别名（点按钮触发，不走自动保存） */
async function saveAlias() {
  if (savingAlias.value) return;
  savingAlias.value = true;
  try {
    await instances.patch({ id: props.instanceId, alias: aliasDraft.value });
    message.success(t("instanceSettings.aliasSaved"));
  } catch (e) {
    message.error(String(e));
  } finally {
    savingAlias.value = false;
  }
}

let saveTimer: ReturnType<typeof setTimeout> | null = null;
let skipFirstSave = true;
watch(
  edit,
  () => {
    if (skipFirstSave) {
      skipFirstSave = false;
      return;
    }
    if (saveTimer) clearTimeout(saveTimer);
    saveTimer = setTimeout(saveSettings, 500);
  },
  { deep: true }
);

onMounted(() => {
  detectJava();
  startPolling();
});
onBeforeUnmount(() => {
  stopPolling();
  if (saveTimer) clearTimeout(saveTimer);
});
</script>

<template>
  <div class="settings-grid">
    <div class="set-card glass">
      <h4>{{ t("instanceSettings.javaRuntime") }}</h4>
      <div class="java-req">
        <span class="req-label">{{ t("instanceSettings.gameRequires") }}</span>
        <span class="req-val">Java {{ requiredJava ?? "?" }}+</span>
        <button class="mini-btn" :disabled="autoSelecting" @click="autoSelectJava">
          {{ t("instanceSettings.autoSelect") }}
        </button>
        <button
          v-if="needDownload && requiredJava"
          class="mini-btn primary"
          :disabled="downloadingJava"
          @click="downloadJava(requiredJava)"
        >
          <IconDownload />
          {{ downloadingJava ? t("instanceSettings.downloading") : t("instanceSettings.downloadJava", { version: requiredJava }) }}
        </button>
      </div>
      <div class="java-row">
        <input v-model="edit.java_path" class="text-input mono" :placeholder="t('instanceSettings.javaPathPlaceholder')" />
        <button class="mini-btn" @click="pickJava">{{ t("instanceSettings.browse") }}</button>
        <button class="mini-btn" @click="detectJava">{{ t("instanceSettings.refreshList") }}</button>
      </div>
      <div v-if="javaCandidates.length" class="java-list">
        <button
          v-for="j in javaCandidates.slice(0, 10)"
          :key="j.path"
          class="java-item"
          :class="{ active: edit.java_path === j.path }"
          @click="edit.java_path = j.path"
        >
          <span class="java-name">Java {{ j.major }} ({{ j.version }})</span>
          <span class="java-path">{{ j.path }}</span>
        </button>
      </div>
      <p class="hint">{{ t("instanceSettings.javaHint") }}</p>
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.memoryAllocation") }}</h4>
      <div class="mem-modes">
        <button
          type="button"
          class="mem-mode"
          :class="{ active: edit.memory_mode === 'global' }"
          @click="edit.memory_mode = 'global'"
        >
          {{ t("instanceSettings.memoryModeGlobal") }}
        </button>
        <button
          type="button"
          class="mem-mode"
          :class="{ active: edit.memory_mode === 'auto' }"
          @click="edit.memory_mode = 'auto'"
        >
          {{ t("instanceSettings.memoryModeAuto") }}
        </button>
        <button
          type="button"
          class="mem-mode"
          :class="{ active: edit.memory_mode === 'custom' }"
          @click="edit.memory_mode = 'custom'"
        >
          {{ t("instanceSettings.memoryModeCustom") }}
        </button>
      </div>

      <template v-if="edit.memory_mode === 'custom'">
        <NSlider
          v-model:value="edit.max_memory_mb"
          :min="1024"
          :max="sliderMax"
          :step="256"
          :tooltip="false"
        />
        <div class="range-labels"><span>1 GB</span><span>{{ fmtMem(sliderMax) }}</span></div>
        <div class="mem-current">{{ edit.max_memory_mb }} MB</div>
      </template>

      <div v-else class="mem-current">
        {{ effectiveMemory }} MB
        <span v-if="edit.memory_mode === 'global' && globalMemoryMode === 'auto'" class="mem-mode-note">{{ t("instanceSettings.globalAutoNote") }}</span>
        <span v-else-if="edit.memory_mode === 'global'" class="mem-mode-note">{{ t("instanceSettings.globalManualNote") }}</span>
        <span v-else-if="edit.memory_mode === 'auto'" class="mem-mode-note">{{ t("instanceSettings.autoNote") }}</span>
      </div>

      <div class="mem-gauge">
        <div class="mem-gauge-track">
          <div class="mem-gauge-used" :style="{ width: usedPercent + '%' }"></div>
          <div
            class="mem-gauge-alloc"
            :style="{ left: allocStart + '%', width: allocWidth + '%' }"
          ></div>
        </div>
        <div class="mem-gauge-labels">
          <span><i class="dot used"></i>{{ t("instanceSettings.usedMemory", { used: fmtMem(memUsed), percent: usedPercent }) }}</span>
          <span><i class="dot alloc"></i>{{ t("instanceSettings.allocMemory", { alloc: fmtMem(effectiveMemory), percent: allocPercent }) }}</span>
          <span><i class="dot total"></i>{{ t("instanceSettings.totalMemory", { total: fmtMem(memTotal), available: fmtMem(memAvailable) }) }}</span>
        </div>
      </div>
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.aliasTitle") }}</h4>
      <div class="alias-row">
        <input
          v-model="aliasDraft"
          class="text-input mono"
          :placeholder="t('instanceSettings.aliasPlaceholder')"
          @keydown.enter="saveAlias"
        />
        <button
          class="mini-btn"
          :disabled="savingAlias || aliasDraft === (instance?.alias ?? '')"
          @click="saveAlias"
        >
          {{ savingAlias ? t("instanceSettings.savingAlias") : t("instanceSettings.save") }}
        </button>
      </div>
      <p class="hint">
        {{ t("instanceSettings.aliasHintPrefix") }}<code>qookix://launch/{{ aliasDraft || t("instanceSettings.aliasDefault") }}</code>{{ t("instanceSettings.aliasHintSuffix") }}
      </p>
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.jvmArgsTitle") }}</h4>
      <textarea v-model="edit.jvm_args" class="text-input mono" rows="3" :placeholder="t('instanceSettings.jvmArgsPlaceholder')" />
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.gameArgsTitle") }}</h4>
      <input v-model="edit.game_args" class="text-input mono" :placeholder="t('instanceSettings.gameArgsPlaceholder')" />
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.account") }}</h4>
      <n-select
        v-model:value="edit.account_id"
        :options="[
          { label: t('instanceSettings.followGlobalAccount', { name: accounts.current?.username ?? t('instanceSettings.notSelected') }), value: '' },
          ...accounts.accounts.map((a) => ({
            label: a.type === 'microsoft' ? t('instanceSettings.microsoftAccount', { name: a.username }) : t('instanceSettings.offlineAccount', { name: a.username }),
            value: a.uuid,
          })),
        ]"
      />
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.resolutionTitle") }}</h4>
      <div class="res-row">
        <input v-model="edit.resolution_w" class="text-input" :placeholder="t('instanceSettings.resolutionWidthPlaceholder')" />
        <span>×</span>
        <input v-model="edit.resolution_h" class="text-input" :placeholder="t('instanceSettings.resolutionHeightPlaceholder')" />
      </div>
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.iconTitle") }}</h4>
      <div class="icon-pick">
        <div class="icon-preview">
          <AppIcon :name="edit.icon" />
        </div>
        <button class="qx-btn" @click="showIconPicker = true">{{ t("instanceSettings.selectIcon") }}</button>
      </div>
    </div>

    <div class="set-card glass">
      <h4>{{ t("instanceSettings.autoBackupTitle") }}</h4>
      <div class="auto-backup-row">
        <span>{{ t("instanceSettings.autoBackupLabel") }}</span>
        <n-switch v-model:value="edit.auto_backup_on_exit" />
      </div>
      <p class="hint" style="margin: 10px 0 0; font-size: var(--fs-xs); color: var(--text-3); line-height: 1.5">
        {{ t("instanceSettings.autoBackupHint") }}
      </p>
    </div>

    <IconPickerDialog
      v-model:show="showIconPicker"
      :value="edit.icon"
      :instance-id="instanceId"
      @save="edit.icon = $event"
    />
  </div>
</template>

<style scoped>
.settings-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(320px, 1fr));
  gap: 14px;
}
.set-card {
  padding: 16px;
}
.set-card h4 {
  margin: 0 0 12px;
  font-size: var(--fs-base);
}
.auto-backup-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  font-size: var(--fs-sm);
}
.alias-row {
  display: flex;
  gap: 8px;
  align-items: center;
}
.alias-row .text-input {
  flex: 1;
  min-width: 0;
}
.alias-row .mini-btn {
  flex-shrink: 0;
  white-space: nowrap;
}
.java-req {
  display: flex;
  align-items: center;
  gap: 10px;
  margin-bottom: 10px;
  font-size: var(--fs-sm);
}
.req-label {
  color: var(--text-3);
}
.req-val {
  color: var(--accent);
  font-weight: 700;
}
.java-row {
  display: flex;
  gap: 8px;
}
.text-input {
  flex: 1;
  min-width: 0;
}
textarea.text-input {
  resize: vertical;
  width: 100%;
}
.java-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 10px;
  max-height: 200px;
  overflow-y: auto;
}
.java-item {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 7px 12px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border);
  background: transparent;
  color: var(--text-2);
  cursor: pointer;
  font-family: inherit;
  text-align: left;
}
.java-name {
  font-size: var(--fs-sm);
  font-weight: 600;
  color: var(--text-1);
}
.java-path {
  font-size: var(--fs-2xs);
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.java-item.active {
  border-color: var(--accent-05);
  background: var(--accent-soft);
  color: var(--accent);
}
.range-labels {
  display: flex;
  justify-content: space-between;
  font-size: var(--fs-2xs);
  color: var(--text-3);
}
.mem-modes {
  display: flex;
  gap: 8px;
  margin-bottom: 10px;
  flex-wrap: wrap;
}
.mem-mode {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 12px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border);
  background: var(--w-04);
  font-family: inherit;
  font-size: var(--fs-sm);
  line-height: inherit;
  cursor: pointer;
  color: var(--text-2);
  transition: all 0.12s;
}
.mem-mode:hover {
  background: var(--w-08);
}
.mem-mode.active {
  border-color: var(--accent);
  color: var(--accent);
  background: color-mix(in srgb, var(--accent) 12%, transparent);
}
.mem-current {
  font-size: var(--fs-base);
  font-weight: 600;
  color: var(--accent);
  margin-top: 6px;
}
.mem-mode-note {
  font-size: var(--fs-xs);
  font-weight: 400;
  color: var(--text-3);
}
.mem-gauge {
  margin-top: 14px;
}
.mem-gauge-track {
  position: relative;
  height: 10px;
  border-radius: var(--r-xs);
  background: var(--w-08);
  overflow: hidden;
}
.mem-gauge-used,
.mem-gauge-alloc {
  position: absolute;
  top: 0;
  bottom: 0;
  height: 100%;
  /* 两端圆角由外层 track 的 overflow:hidden 统一裁剪，
     两段之间保持直角无缝衔接，铺满整个轨道 */
  transition: width 0.2s, left 0.2s;
}
.mem-gauge-used {
  left: 0;
  background: linear-gradient(90deg, var(--info), var(--info-22));
}
.mem-gauge-alloc {
  background: linear-gradient(90deg, var(--accent), var(--accent-hover));
}
.mem-gauge-labels {
  display: flex;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 4px;
  font-size: var(--fs-2xs);
  color: var(--text-3);
  margin-top: 6px;
}
.mem-gauge-labels span {
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.dot {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  display: inline-block;
}
.dot.used {
  background: var(--info);
}
.dot.alloc {
  background: var(--accent);
}
.dot.total {
  background: var(--text-3);
}
.res-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.icon-pick {
  display: flex;
  align-items: center;
  gap: 10px;
}
.icon-preview {
  width: 38px;
  height: 38px;
  border-radius: var(--r-md);
  overflow: hidden;
  background: transparent;
  position: relative;
  flex-shrink: 0;
  box-sizing: border-box;
}
.icon-preview :deep(.app-icon) {
  position: absolute;
  inset: 0;
  font-size: 18px;
}
.hint {
  font-size: var(--fs-xs);
  color: var(--text-3);
  margin-top: 4px;
}
</style>
