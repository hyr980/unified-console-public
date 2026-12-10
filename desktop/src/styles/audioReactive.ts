/**
 * 背景圆点矩阵音频响应偏好（纯前端本地持久化）。
 *
 * - `enabled`：总开关（默认关闭；关闭时不启后台 WASAPI 采集线程）
 * - `bottomSpectrum`：子开关 1 — 底部固定微光频谱轻浪
 * - `cursorReactive`：子开关 2 — 鼠标所在区域光晕随节拍律动
 */

export interface AudioReactiveConfig {
  enabled: boolean;
  bottomSpectrum: boolean;
  cursorReactive: boolean;
}

export interface AudioSpectrumFrame {
  active: boolean;
  level: number;
  bass: number;
  mid: number;
  high: number;
  bands: number[];
}

const STORAGE_KEY = 'uc-desktop-audio-reactive';

const DEFAULT_CONFIG: AudioReactiveConfig = {
  enabled: false,
  bottomSpectrum: true,
  cursorReactive: true,
};

export function loadAudioReactiveConfig(): AudioReactiveConfig {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_CONFIG };
    const parsed = JSON.parse(raw) as Partial<AudioReactiveConfig> | null;
    if (!parsed || typeof parsed !== 'object') return { ...DEFAULT_CONFIG };
    return {
      enabled: parsed.enabled === true,
      bottomSpectrum: parsed.bottomSpectrum !== false,
      cursorReactive: parsed.cursorReactive !== false,
    };
  } catch {
    return { ...DEFAULT_CONFIG };
  }
}

export function saveAudioReactiveConfig(cfg: AudioReactiveConfig): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(cfg));
  } catch {
    // ignore storage errors
  }
}

/** 当前是否需要真正开启后台 WASAPI 采集（总开关开、至少一个子开关开、且界面动效未关闭）。 */
export function shouldCaptureAudio(cfg: AudioReactiveConfig, animationsEnabled: boolean): boolean {
  return animationsEnabled && cfg.enabled && (cfg.bottomSpectrum || cfg.cursorReactive);
}
