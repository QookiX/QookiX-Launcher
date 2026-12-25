import { ref } from "vue";

// AI 自动修复流程会反复启动实例并捕获 launch://crash 做诊断，
// 这段时间不该把崩溃弹窗甩给用户。CrashDialog 监听事件时检查此开关，
// verifyAndFix 开始时置 true、结束时复位，不影响其它订阅者拿到事件。
export const suppressCrashDialog = ref(false);

/** 在指定异步流程内抑制崩溃弹窗，任何退出路径都会复位开关。 */
export async function withCrashDialogSuppressed<T>(run: () => Promise<T>): Promise<T> {
  suppressCrashDialog.value = true;
  try {
    return await run();
  } finally {
    suppressCrashDialog.value = false;
  }
}
