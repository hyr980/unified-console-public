import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export type TauriInvokeFn = <T = unknown>(
  cmd: string,
  args?: Record<string, unknown>,
) => Promise<T>;
export type TauriEventListenFn = <T = unknown>(
  event: string,
  handler: (event: { payload: T }) => void,
) => Promise<() => void>;

/** Official imported APIs work without withGlobalTauri; browser previews stay IPC-free. */
export function isTauriDesktop(): boolean {
  return typeof window !== 'undefined' && isTauri();
}

export function getTauriInvoke(): TauriInvokeFn | null {
  return isTauriDesktop() ? invoke : null;
}

export function getTauriEventListen(): TauriEventListenFn | null {
  return isTauriDesktop() ? listen : null;
}
