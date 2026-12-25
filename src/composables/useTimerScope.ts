import { onScopeDispose } from "vue";

/**
 * 收集组件内创建的定时器，并在所属作用域销毁时统一释放。
 * 用于替代散落各处的裸 setTimeout/setInterval，避免卸载后回调仍写响应式状态。
 */
export function useTimerScope() {
  const timeouts = new Set<ReturnType<typeof setTimeout>>();
  const intervals = new Set<ReturnType<typeof setInterval>>();

  function delay(fn: () => void, ms: number): ReturnType<typeof setTimeout> {
    const id = setTimeout(() => {
      timeouts.delete(id);
      fn();
    }, ms);
    timeouts.add(id);
    return id;
  }

  function repeat(fn: () => void, ms: number): ReturnType<typeof setInterval> {
    const id = setInterval(fn, ms);
    intervals.add(id);
    return id;
  }

  function cancel(id: ReturnType<typeof setTimeout> | ReturnType<typeof setInterval> | null | undefined) {
    if (id == null) return;
    if (timeouts.delete(id as ReturnType<typeof setTimeout>)) clearTimeout(id as ReturnType<typeof setTimeout>);
    if (intervals.delete(id as ReturnType<typeof setInterval>)) clearInterval(id as ReturnType<typeof setInterval>);
  }

  function clearAll() {
    for (const id of timeouts) clearTimeout(id);
    for (const id of intervals) clearInterval(id);
    timeouts.clear();
    intervals.clear();
  }

  onScopeDispose(clearAll);
  return { delay, repeat, cancel, clearAll };
}
