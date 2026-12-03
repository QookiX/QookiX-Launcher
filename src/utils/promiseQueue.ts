const pending = new WeakMap<object, Promise<unknown>>();

/**
 * 按对象作用域串行化异步操作（如 store 的持久化写入）。
 * 前一个操作失败也不阻塞后续操作；返回的 Promise 仍会向调用方抛出自身错误。
 */
export function enqueue<T>(scope: object, operation: () => Promise<T>): Promise<T> {
  const previous = pending.get(scope) ?? Promise.resolve();
  const next = previous.catch(() => {}).then(operation);
  pending.set(scope, next.then(() => {}, () => {}));
  return next;
}
