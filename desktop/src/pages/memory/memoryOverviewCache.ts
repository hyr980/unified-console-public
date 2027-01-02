/** Ephemeral single-instance graph snapshot. No disk cache or cross-instance reuse. */
export class MemoryOverviewCache<T> {
  private entry?: { key: string; value?: T; loadedAt?: number; pending?: Promise<T> };
  private readonly ttlMs:number;
  private readonly now:()=>number;
  constructor(ttlMs=5*60_000,now=Date.now){this.ttlMs=ttlMs;this.now=now;}
  peek(key: string) { return key && this.entry?.key === key ? this.entry.value : undefined; }
  load(key: string, request: () => Promise<T>, force = false): Promise<T> {
    if (!key) return Promise.reject(Error('记忆服务尚未就绪'));
    if (this.entry?.key !== key) this.entry = { key };
    const current = this.entry;
    if (current.pending && !force) return current.pending;
    if (!force && current.value && current.loadedAt != null && this.now() - current.loadedAt < this.ttlMs)
      return Promise.resolve(current.value);
    const pending = Promise.resolve().then(request).then(value => {
      if (this.entry === current && current.pending === pending) { current.value = value; current.loadedAt = this.now(); }
      return value;
    }).finally(() => { if (current.pending === pending) current.pending = undefined; });
    current.pending = pending;
    return pending;
  }
}
