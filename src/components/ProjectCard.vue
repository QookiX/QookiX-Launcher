<script setup lang="ts">
import { computed, ref } from "vue";
import { useRouter } from "vue-router";
import { IconBox, IconCheck, IconClock, IconCopy, IconDownload, IconStar, IconStarFilled } from "./icons";
import { translateCategory } from "../utils/categories";
import { fmtRelative as fmtDate, fmtCount as fmt } from "../utils/format";
import { copyText } from "../utils/clipboard";
import type { ProjectHit } from "../types";
import { useI18n } from "vue-i18n";

const props = withDefaults(
  defineProps<{
    project: ProjectHit;
    view?: "grid" | "list" | "compact";
    /** 翻译选择模式：点击卡片 = 翻译这条，而不是打开详情 */
    translateMode?: boolean;
    /** 该卡片的翻译请求是否进行中 */
    translating?: boolean;
    /** 已取到的中文描述；null = 未翻译 */
    translatedDesc?: string | null;
    /** 在所选实例中已安装 */
    installed?: boolean;
    /** 发现页选中的游戏版本，跳详情页时带上作为版本 tab 默认筛选 */
    mcVersion?: string;
    /** 已在收藏夹里 */
    favorite?: boolean;
    /** 资源类型（模组 / 整合包 / …）；收藏夹这种混合列表才传，普通分类页不重复显示 */
    typeLabel?: string;
  }>(),
  { view: "grid", translateMode: false, translating: false, translatedDesc: null, installed: false, mcVersion: "", favorite: false, typeLabel: "" }
);
const emit = defineEmits<{
  install: [p: ProjectHit];
  translate: [p: ProjectHit];
  favorite: [p: ProjectHit];
}>();

const { t } = useI18n();
const router = useRouter();

function onCardClick() {
  if (props.translateMode) emit("translate", props.project);
  else router.push({ name: "project-detail", params: { provider: props.project.provider, id: props.project.id }, query: props.mcVersion ? { mc: props.mcVersion } : undefined });
}

const cardClass = computed(() => [
  "view-" + props.view,
  { "in-translate": props.translateMode, "is-translating": props.translating },
]);
const iconError = ref(false);

const copied = ref(false);
async function copyName() {
  try {
    await copyText(props.project.title);
    copied.value = true;
    setTimeout(() => (copied.value = false), 1500);
  } catch {
    /* 剪贴板不可用时忽略 */
  }
}

</script>

<template>
  <div class="p-card glass" :class="cardClass" @click="onCardClick">
    <template v-if="view === 'grid'">
      <div class="p-main">
        <div class="p-icon-wrap">
          <img v-if="project.icon_url && !iconError" :src="project.icon_url" class="p-icon" alt="" loading="lazy" @error="iconError = true" />
          <div v-else class="p-icon ph"><IconBox /></div>
        </div>
        <div class="p-body">
          <div class="p-title-row">
            <button type="button" class="p-title text-ellipsis qx-title-action" :title="project.title" @click.stop="onCardClick">{{ project.title }}</button>
            <span v-if="typeLabel" class="type-chip">{{ typeLabel }}</span>
          </div>
          <div class="p-author">
            {{ project.author }}
            <span v-if="fmtDate(project.updated)" class="p-updated"><IconClock /> {{ fmtDate(project.updated) }}</span>
          </div>
          <Transition name="descfade" mode="out-in">
            <div v-if="translating" key="t" class="p-desc desc-loading"><span class="shimmer-bar"></span></div>
            <div v-else :key="translatedDesc ? 'zh' : 'en'" class="p-desc" :title="translatedDesc ?? project.description">{{ translatedDesc ?? project.description }}</div>
          </Transition>
          <div class="p-cats">
            <span v-for="c in project.categories.slice(0, 3)" :key="c" class="cat">{{ translateCategory(c) }}</span>
          </div>
        </div>
      </div>
      <div class="p-foot">
        <div class="p-stats">
          <span class="provider-badge" :class="project.provider">{{ project.provider === 'modrinth' ? 'Modrinth' : 'CurseForge' }}</span>
          <span class="dl"><IconDownload /><span>{{ fmt(project.downloads) }}</span></span>
        </div>
        <div class="p-actions">
          <button
            class="copy-btn fav-btn"
            :class="{ on: favorite }"
            :title="favorite ? t('projectCard.unfavorite') : t('projectCard.favorite')"
            @click.stop="emit('favorite', project)"
          >
            <IconStarFilled v-if="favorite" />
            <IconStar v-else />
          </button>
          <button
            class="copy-btn"
            :title="copied ? t('projectCard.copied') : t('projectCard.copyName')"
            @click.stop="copyName"
          >
            <IconCheck v-if="copied" />
            <IconCopy v-else />
          </button>
          <button class="install-btn" :class="{ installed }" :disabled="installed" @click.stop="emit('install', project)">
            <IconCheck v-if="installed" /><IconDownload v-else /> {{ installed ? t("projectCard.installed") : t("projectCard.install") }}
          </button>
        </div>
      </div>
    </template>

    <template v-else>
      <div class="p-icon-wrap">
        <img v-if="project.icon_url && !iconError" :src="project.icon_url" class="p-icon" alt="" loading="lazy" @error="iconError = true" />
        <div v-else class="p-icon ph"><IconBox /></div>
      </div>
      <div class="p-body">
        <div class="p-meta">
          <div class="p-title-row">
            <button type="button" class="p-title text-ellipsis qx-title-action" :title="project.title" @click.stop="onCardClick">{{ project.title }}</button>
            <span v-if="typeLabel" class="type-chip">{{ typeLabel }}</span>
          </div>
          <div class="p-author">{{ project.author }}</div>
        </div>
        <Transition v-if="view === 'list'" name="descfade" mode="out-in">
          <div v-if="translating" key="t" class="p-desc desc-loading"><span class="shimmer-bar"></span></div>
          <div v-else :key="translatedDesc ? 'zh' : 'en'" class="p-desc" :title="translatedDesc ?? project.description">{{ translatedDesc ?? project.description }}</div>
        </Transition>
        <div class="p-cats">
          <span v-for="c in project.categories.slice(0, 3)" :key="c" class="cat">{{ translateCategory(c) }}</span>
        </div>
      </div>
      <div class="p-side">
        <div class="p-stats">
          <span class="provider-badge" :class="project.provider">{{ project.provider === 'modrinth' ? 'Modrinth' : 'CurseForge' }}</span>
          <span class="dl"><IconDownload /> {{ fmt(project.downloads) }}</span>
          <span v-if="fmtDate(project.updated)" class="up"><IconClock /> {{ fmtDate(project.updated) }}</span>
        </div>
        <div class="p-side-actions">
          <button
            class="copy-btn fav-btn"
            :class="{ on: favorite }"
            :title="favorite ? t('projectCard.unfavorite') : t('projectCard.favorite')"
            @click.stop="emit('favorite', project)"
          >
            <IconStarFilled v-if="favorite" />
            <IconStar v-else />
          </button>
          <button
            class="copy-btn"
            :title="copied ? t('projectCard.copied') : t('projectCard.copyName')"
            @click.stop="copyName"
          >
            <IconCheck v-if="copied" />
            <IconCopy v-else />
          </button>
          <button class="install-btn" :class="{ installed }" :disabled="installed" @click.stop="emit('install', project)">
            <IconCheck v-if="installed" /><IconDownload v-else /> {{ installed ? t("projectCard.installed") : t("projectCard.install") }}
          </button>
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.p-card {
  display: flex;
  flex-direction: column;
  padding: 18px;
  gap: 14px;
  cursor: pointer;
  box-shadow: var(--card-shadow);
  transition: transform 0.1s ease, box-shadow var(--dur-md) var(--ease-out);
  position: relative;
  overflow: hidden;
}
/* 悬停与实例卡 / 服务器卡同一套：深色下是 accent 细环（没有黑色投影），
   浅色下是浅投影 + 细环。卡片本身是 .glass，静止态不额外加边框。 */
.p-card:hover {
  box-shadow: var(--card-shadow-hover);
}
.p-card:active {
  transform: scale(0.97);
}
.copy-btn {
  width: 30px;
  height: 30px;
  border: 1px solid var(--border);
  background: transparent;
  color: var(--text-2);
  border-radius: var(--r-sm);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  font-size: var(--fs-sm);
  transition: all 0.12s;
}
.copy-btn:hover {
  color: var(--accent);
  border-color: var(--accent-05);
}
/* 收藏状态：实心星 + 主题色浅底，和旁边两颗中性按钮区分开 */
.fav-btn.on {
  color: var(--accent);
  border-color: var(--accent-35);
  background: var(--accent-soft);
}
.fav-btn.on:hover {
  color: var(--accent-hover);
  border-color: var(--accent-50);
}
.p-side-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}
.p-card.view-list,
.p-card.view-compact {
  flex-direction: row;
  align-items: center;
  gap: 14px;
}
.p-card.view-compact {
  padding: 5px 12px;
  gap: 10px;
}
.p-card.view-list .p-icon,
.p-card.view-compact .p-icon {
  width: 46px;
  height: 46px;
}
.p-card.view-compact .p-icon {
  width: 30px;
  height: 30px;
  border-radius: var(--r-sm);
}
.p-card.view-compact .p-icon.ph {
  font-size: var(--fs-md);
}
.p-card.view-compact .p-cats {
  display: none;
}
.p-card.view-compact .p-meta {
  display: flex;
  align-items: baseline;
  gap: 8px;
  min-width: 0;
}
.p-card.view-compact .p-title {
  font-size: var(--fs-xs);
  margin-bottom: 0;
}
.p-card.view-compact .p-title-row {
  margin-bottom: 0;
}
/* 紧凑行一屏塞很多条，标签收小一号，不抢标题的位置 */
.p-card.view-compact .type-chip {
  font-size: var(--fs-2xs);
  padding: 0 5px;
}
.p-card.view-compact .p-author {
  margin-bottom: 0;
  flex-shrink: 0;
}
.p-card.view-compact .install-btn {
  padding: 4px 9px;
  font-size: var(--fs-2xs);
  border-radius: var(--r-xs);
}
.p-card.view-compact .copy-btn {
  width: 26px;
  height: 26px;
  border-radius: var(--r-xs);
  font-size: var(--fs-xs);
}
.p-side {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 8px;
  flex-shrink: 0;
}
.p-card.view-compact .p-side {
  flex-direction: row;
  align-items: center;
  gap: 6px;
}
.p-card.view-compact .p-stats {
  gap: 6px;
  font-size: var(--fs-2xs);
}
.p-main {
  display: flex;
  gap: 13px;
  flex: 1;
}
.p-icon-wrap {
  flex-shrink: 0;
}
.p-icon {
  width: 52px;
  height: 52px;
  border-radius: var(--r-md);
  object-fit: cover;
  background: var(--w-05);
}
.p-icon.ph {
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 22px;
  color: var(--text-3);
}
.p-body {
  min-width: 0;
  flex: 1;
}
/* 标题行：标题自己可截断，资源类型标签固定跟在后面 —— 放页脚会被下载量/关注数挤掉 */
.p-title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  margin-bottom: 2px;
}
.p-title {
  font-weight: 700;
  font-size: var(--fs-base);
  min-width: 0;
}
.p-author {
  font-size: var(--fs-2xs);
  color: var(--text-3);
  margin-bottom: 6px;
  display: flex;
  align-items: center;
  gap: 8px;
}
.p-updated {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: var(--fs-2xs);
}
.p-desc {
  font-size: var(--fs-xs);
  color: var(--text-2);
  line-height: 1.5;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  margin-bottom: 7px;
}
.p-cats {
  display: flex;
  gap: 5px;
  flex-wrap: wrap;
}
.cat {
  font-size: var(--fs-2xs);
  background: var(--w-07);
  color: var(--text-3);
  padding: 1px 7px;
  border-radius: var(--r-xs);
}
.p-foot {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: var(--sp-3);
  border-top: 1px solid var(--border);
  padding-top: 10px;
}
.p-stats {
  display: flex;
  align-items: center;
  gap: 9px;
  font-size: var(--fs-2xs);
  color: var(--text-3);
}
.p-stats svg {
  font-size: var(--fs-2xs);
  vertical-align: -1px;
}
.p-foot .p-stats,
.p-foot .dl {
  min-width: 0;
}
.p-foot .dl svg {
  flex-shrink: 0;
}
.p-foot .dl span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.dl,
.up {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}
.provider-badge {
  font-size: var(--fs-2xs);
  padding: 1px 7px;
  border-radius: var(--r-xs);
  font-weight: 600;
}
.provider-badge.modrinth {
  background: rgba(0, 175, 92, 0.15);
  color: #2bbd6e;
}
.provider-badge.curseforge {
  background: rgba(241, 100, 54, 0.15);
  color: #f17a36;
}
/* 资源类型（模组 / 整合包 / …）：跟在标题后面，不参与页脚那排统计的宽度竞争 */
.type-chip {
  flex-shrink: 0;
  font-size: var(--fs-2xs);
  padding: 1px 7px;
  border-radius: var(--r-xs);
  font-weight: 600;
  background: var(--accent-soft);
  color: var(--accent);
  white-space: nowrap;
}
.install-btn {
  display: inline-flex;
  align-items: center;
  flex-shrink: 0;
  gap: 6px;
  white-space: nowrap;
  border: none;
  background: linear-gradient(135deg, var(--accent), var(--accent-deep));
  color: var(--accent-contrast);
  border-radius: var(--r-sm);
  padding: 6px 13px;
  font-size: var(--fs-xs);
  font-weight: 700;
  cursor: pointer;
  font-family: inherit;
  transition: filter 0.12s;
}
.install-btn:hover {
  filter: brightness(1.1);
}
.install-btn.installed {
  background: rgba(76, 175, 80, 0.18);
  color: #4caf50;
  cursor: default;
}
.install-btn.installed:hover {
  filter: none;
}
.p-actions {
  display: flex;
  flex-shrink: 0;
  gap: 6px;
  align-items: center;
}
/* ---- 翻译选择模式 / 描述切换动画 ---- */
.p-card.in-translate {
  cursor: copy;
  outline: 1px dashed var(--w-20);
  outline-offset: -1px;
}
.p-card.in-translate:hover {
  border-color: var(--accent-35);
}
.p-card.is-translating {
  pointer-events: none;
}
.p-card.is-translating::after {
  content: "";
  position: absolute;
  inset: 0;
  background: linear-gradient(105deg, transparent 42%, var(--w-08) 50%, transparent 58%);
  transform: translateX(-100%);
  animation: card-sweep 1.2s ease-in-out infinite;
  pointer-events: none;
}
@keyframes card-sweep {
  to {
    transform: translateX(100%);
  }
}
.desc-loading {
  display: flex;
  align-items: center;
}
.shimmer-bar {
  display: block;
  height: 12px;
  width: 72%;
  border-radius: var(--r-xs);
  background: linear-gradient(90deg, var(--w-04), var(--w-10), var(--w-04));
  background-size: 200% 100%;
  animation: bar-slide 1.2s ease-in-out infinite;
}
@keyframes bar-slide {
  to {
    background-position: -200% 0;
  }
}
.descfade-enter-active,
.descfade-leave-active {
  transition: opacity 0.25s ease;
}
.descfade-enter-from,
.descfade-leave-to {
  opacity: 0;
}
</style>
