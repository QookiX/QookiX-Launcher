<script setup lang="ts">
import { ref } from "vue";
import { useRouter } from "vue-router";
import { invoke } from "@tauri-apps/api/core";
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
  estimated?: { mod_count?: number; ram_gb?: number; download_mb?: number };
}

const MC_VERSIONS = ["1.21.4", "1.21.1", "1.20.6", "1.20.1", "1.19.2", "1.18.2", "1.16.5", "1.12.2"];

const prompt = ref("");
const mc = ref("1.21.1");
const loader = ref("neoforge");
const loading = ref(false);
const pack = ref<WishPack | null>(null);
const chosen = ref<Set<string>>(new Set());
const installing = ref(false);
const cancelled = ref(false);
const router = useRouter();
const progress = ref({ done: 0, total: 0, text: "" });
const failed = ref<string[]>([]);
const errorMsg = ref("");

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

async function generate() {
  if (!prompt.value.trim()) return;
  loading.value = true;
  errorMsg.value = "";
  failed.value = [];
  try {
    const p = await invoke<WishPack>("wish_generate", {
      prompt: prompt.value,
      mc: mc.value,
      loader: loader.value,
    });
    pack.value = p;
    chosen.value = new Set(p.mods.map(modKey));
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    loading.value = false;
  }
}

async function install() {
  if (!pack.value) return;
  const list = pack.value.mods.filter((m) => chosen.value.has(modKey(m)));
  if (!list.length) return;
  installing.value = true;
  cancelled.value = false;
  failed.value = [];
  const targetMc = pack.value.mc || mc.value;
  const targetLoader = pack.value.loader || loader.value;
  progress.value = { done: 0, total: list.length, text: "创建实例…" };
  let inst: any = null;
  try {
    const name = (pack.value.name || "许愿整合包").slice(0, 40);
    inst = await api.createInstance(name, targetMc, targetLoader, null);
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
    for (let i = 0; i < list.length; i++) {
      if (cancelled.value) break;
      const m = list[i];
      const label = m.name_zh || m.name_en || m.id;
      progress.value = { done: i, total: list.length, text: `安装 ${i + 1}/${list.length}：${label}` };
      try {
        const res = await api.projectVersions(m.platform, m.id, targetMc, targetLoader, 0, false);
        const v = res.versions?.[0];
        if (!v) {
          failed.value.push(`${label}：没有适配 ${targetMc} / ${targetLoader} 的版本`);
          continue;
        }
        await api.installContent(inst.id, m.platform, m.id, v.id, "mod");
      } catch (e) {
        failed.value.push(`${label}：${String(e).slice(0, 90)}`);
      }
      progress.value = { done: i + 1, total: list.length, text: `已处理 ${i + 1}/${list.length}` };
    }
    progress.value.text = cancelled.value
      ? `已取消，已安装 ${progress.value.done}/${list.length}`
      : failed.value.length
        ? `完成，${failed.value.length} 个失败`
        : "全部安装完成";
  } catch (e) {
    errorMsg.value = String(e);
  } finally {
    installing.value = false;
    if (!cancelled.value && inst?.id) {
      router.push({ name: "instance", params: { id: String(inst.id) } });
    }
  }
}
</script>

<template>
  <div class="qx-page wish-page">
    <header class="wish-head">
      <h1>许愿整合包</h1>
      <p class="hint">
        描述想和谁玩、要什么玩法、电脑配置如何，服务端会检索并补全前置，给出一份可安装清单。
        <strong>需要登录 QookiX 账号</strong>，每个自然日限生成 1 个整合包。
      </p>
    </header>

    <section class="wish-form glass">
      <textarea
        v-model="prompt"
        rows="3"
        placeholder="例如：想和两个朋友联机，要有机械动力和魔法类，电脑配置一般，别太大"
        @keydown.ctrl.enter="generate"
      ></textarea>
      <div class="wish-row">
        <label class="wish-field">
          <span>版本</span>
          <select v-model="mc">
            <option v-for="v in MC_VERSIONS" :key="v" :value="v">{{ v }}</option>
          </select>
        </label>
        <label class="wish-field">
          <span>加载器</span>
          <select v-model="loader">
            <option value="neoforge">NeoForge</option>
            <option value="fabric">Fabric</option>
            <option value="forge">Forge</option>
            <option value="quilt">Quilt</option>
          </select>
        </label>
        <button class="qx-btn qx-btn--primary" :disabled="loading || !prompt.trim()" @click="generate">
          {{ loading ? "生成中…" : "生成清单" }}
        </button>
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
          <label>
            <input type="checkbox" :checked="chosen.has(modKey(m))" @change="toggle(m)" />
            <span class="wish-name">{{ m.name_zh || m.name_en }}</span>
            <span class="wish-meta">{{ m.platform }} · {{ fmtDownloads(m.downloads) }}</span>
            <span class="wish-reason">{{ m.reason }}</span>
          </label>
        </li>
      </ul>

      <div v-if="pack.warnings?.length" class="wish-warn">
        <p v-for="w in pack.warnings" :key="w">⚠ {{ w }}</p>
      </div>

      <div class="wish-actions">
        <button
          class="qx-btn qx-btn--primary"
          :disabled="installing || chosen.size === 0"
          @click="install"
        >
          {{ installing ? progress.text : `创建实例并安装（${chosen.size}）` }}
        </button>
        <button v-if="installing" class="qx-btn" @click="cancelled = true">取消安装</button>
        <span v-if="installing" class="hint">{{ progress.done }}/{{ progress.total }}</span>
      </div>

      <ul v-if="failed.length" class="wish-fail">
        <li v-for="f in failed" :key="f">✗ {{ f }}</li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.wish-page {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 18px 20px 32px;
  overflow-y: auto;
}
.wish-head h1 {
  font-size: 20px;
  font-weight: 650;
  margin: 0 0 4px;
}
.wish-form,
.wish-result {
  border-radius: 14px;
  padding: 14px 16px;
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
.wish-list label {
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
</style>
