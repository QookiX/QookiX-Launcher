import { ref } from "vue";
import { driver, type Driver, type DriveStep } from "driver.js";
import "driver.js/dist/driver.css";
import router from "../router";
import i18n from "../i18n";
import { useSettingsStore } from "../stores/settings";

// 模块级单例：任意位置 import 均共享同一份向导状态。
const showOnboarding = ref(false);
/** 引导进行中：SideBar 据此临时展开，便于高亮各导航项 */
const tourActive = ref(false);

let driverObj: Driver | null = null;
let pending = false;

/** 指引库：跨页面高亮真实元素 + 气泡详述，按功能逻辑顺序编排。
 *  data.route 标注该步骤所在路由；onNextClick/onPrevClick 据此切换页面，
 *  driver.js 的 waitForElement 等目标页面元素渲染后再高亮。 */
function buildSteps(): DriveStep[] {
  return [
    {
      element: "#app-sidebar",
      popover: {
        title: i18n.global.t("onboarding.sidebarTitle"),
        description: i18n.global.t("onboarding.sidebarDesc"),
      },
    },
    {
      element: "#account-chip",
      popover: {
        title: i18n.global.t("onboarding.accountTitle"),
        description: i18n.global.t("onboarding.accountDesc"),
      },
    },
    {
      element: "#app-content",
      data: { route: "/" },
      popover: {
        title: i18n.global.t("onboarding.homeTitle"),
        description: i18n.global.t("onboarding.homeDesc"),
      },
    },
    {
      element: "#app-content",
      data: { route: "/instances" },
      popover: {
        title: i18n.global.t("onboarding.instancesTitle"),
        description: i18n.global.t("onboarding.instancesDesc"),
      },
    },
    {
      element: "#browse-search",
      data: { route: "/browse" },
      popover: {
        title: i18n.global.t("onboarding.browseTitle"),
        description: i18n.global.t("onboarding.browseDesc"),
      },
    },
    {
      element: "#mp-tabs",
      data: { route: "/multiplayer" },
      popover: {
        title: i18n.global.t("onboarding.multiplayerTitle"),
        description: i18n.global.t("onboarding.multiplayerDesc"),
      },
    },
    {
      element: "#skin-preview",
      data: { route: "/skins" },
      popover: {
        title: i18n.global.t("onboarding.skinsTitle"),
        description: i18n.global.t("onboarding.skinsDesc"),
      },
    },
    {
      element: "#settings-nav",
      data: { route: "/settings" },
      popover: {
        title: i18n.global.t("onboarding.settingsTitle"),
        description: i18n.global.t("onboarding.settingsDesc"),
      },
    },
    {
      element: "#app-content",
      data: { route: "/" },
      popover: {
        title: i18n.global.t("onboarding.finishTitle"),
        description: i18n.global.t("onboarding.finishDesc"),
      },
    },
  ];
}

function open() {
  if (driverObj || pending) return;
  pending = true;
  showOnboarding.value = true;
  // tourActive 让 Dock 进入引导态：禁用单项 hover 展开，避免 driver.js 高亮
  // #app-sidebar 时按钮因 hover 扩宽导致高亮框错位。短暂等待 class 生效与布局稳定。
  tourActive.value = true;
  const steps = buildSteps();
  // 预加载各页面 chunk，避免跨页导航时懒加载导致 waitForElement 超时卡顿
  const preload = Promise.all([
    import("../views/HomeView.vue"),
    import("../views/InstancesView.vue"),
    import("../views/BrowseView.vue"),
    import("../views/MultiplayerView.vue"),
    import("../views/SkinView.vue"),
    import("../views/SettingsView.vue"),
  ]);
  void Promise.all([new Promise((r) => setTimeout(r, 280)), preload])
    .catch(() => {
      // 预加载任一 chunk 失败时不能让 pending 永久为 true，否则向导再也打不开。
      close();
    })
    .then(() => {
    if (!pending) return;
    pending = false;
    driverObj = driver({
      showProgress: true,
      nextBtnText: i18n.global.t("onboarding.nextBtnText"),
      prevBtnText: i18n.global.t("onboarding.prevBtnText"),
      doneBtnText: i18n.global.t("onboarding.doneBtnText"),
      skipMissingElement: true,
      waitForElement: 3000,
      steps,
      // 切换到下一步前，若该步位于其他路由则先导航，driver.js 会 waitForElement 等元素渲染。
      // 注意：定义了 onNextClick 后 driver 不再自动 moveNext，必须手动调用。
      // 跨页导航后 router-view 有 page-rise 过渡（~180ms），过渡中元素带 transform，
      // driver.js 测量到中间位置会导致高亮框/气泡错位，故导航后等过渡结束再 moveNext。
      onNextClick: (_el, _step, opts) => {
        const nextIdx = (opts.state.activeIndex ?? 0) + 1;
        if (nextIdx >= steps.length) {
          opts.driver.destroy();
          return;
        }
        const target = steps[nextIdx]?.data?.route as string | undefined;
        const needNav = !!target && router.currentRoute.value.path !== target;
        if (needNav) router.push(target);
        const act = () => {
          if (driverObj) opts.driver.moveNext();
        };
        needNav ? setTimeout(act, 260) : act();
      },
      onPrevClick: (_el, _step, opts) => {
        const prevIdx = (opts.state.activeIndex ?? 0) - 1;
        const target = steps[prevIdx]?.data?.route as string | undefined;
        const needNav = !!target && router.currentRoute.value.path !== target;
        if (needNav) router.push(target);
        const act = () => {
          if (driverObj) opts.driver.movePrevious();
        };
        needNav ? setTimeout(act, 260) : act();
      },
      onDestroyed: () => {
        driverObj = null;
        showOnboarding.value = false;
        tourActive.value = false;
        try {
          const settings = useSettingsStore();
          void settings.patch({ onboarding_completed: true }).catch(() => {});
        } catch {
          /* Pinia 未激活时忽略 */
        }
      },
    });
    driverObj.drive();
  });
}

function close() {
  pending = false;
  driverObj?.destroy();
  driverObj = null;
  showOnboarding.value = false;
  tourActive.value = false;
}

export function useOnboarding() {
  return { showOnboarding, tourActive, open, close };
}
