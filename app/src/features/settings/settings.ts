import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useMemo, useSyncExternalStore } from "react";

/** `~/.zxt/settings.json` 원문이다. 사용자가 바꾼 값과 이 앱이 모르는 필드만 들어 있다. */
export type RawSettings = Record<string, unknown>;
export const CURSOR_STYLES = { block: "블록", underline: "밑줄", bar: "막대" } as const;
export type TerminalSettings = {
  fontFamily: string;
  fontSize: number;
  lineHeight: number;
  cursorStyle: keyof typeof CURSOR_STYLES;
  cursorBlink: boolean;
};

export const TERMINAL_DEFAULTS: TerminalSettings = {
  fontFamily: '"Cascadia Mono", "D2Coding", "DejaVu Sans Mono", "Malgun Gothic", monospace',
  fontSize: 14,
  lineHeight: 1.15,
  cursorStyle: "block",
  cursorBlink: false,
};
export const FONT_SIZE = { min: 8, max: 32 } as const;
export const LINE_HEIGHT = { min: 1, max: 2 } as const;

export const validFontSize = (value: unknown): value is number =>
  Number.isInteger(value) && (value as number) >= FONT_SIZE.min && (value as number) <= FONT_SIZE.max;
export const validLineHeight = (value: unknown): value is number =>
  typeof value === "number" && value >= LINE_HEIGHT.min && value <= LINE_HEIGHT.max;

export const section = (raw: RawSettings, key: string): Record<string, unknown> => {
  const value = raw[key];
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
};

/** 파일 값 중 형식과 범위가 맞는 것만 쓰고 나머지는 기본값을 쓴다. */
export function terminalSettings(raw: RawSettings): TerminalSettings {
  const t = section(raw, "terminal");
  return {
    fontFamily: typeof t.fontFamily === "string" && t.fontFamily.trim() ? t.fontFamily : TERMINAL_DEFAULTS.fontFamily,
    fontSize: validFontSize(t.fontSize) ? t.fontSize : TERMINAL_DEFAULTS.fontSize,
    lineHeight: validLineHeight(t.lineHeight) ? t.lineHeight : TERMINAL_DEFAULTS.lineHeight,
    cursorStyle: typeof t.cursorStyle === "string" && t.cursorStyle in CURSOR_STYLES ? t.cursorStyle as TerminalSettings["cursorStyle"] : TERMINAL_DEFAULTS.cursorStyle,
    cursorBlink: typeof t.cursorBlink === "boolean" ? t.cursorBlink : TERMINAL_DEFAULTS.cursorBlink,
  };
}

/** 파일에 직접 지정된 터미널 항목이다. 기본값 단추를 켤지 정한다. */
export const terminalOverrides = (raw: RawSettings) => section(raw, "terminal");

/** `settings_get`·`settings_update` 응답과 `settings-changed` 내용이다. 손상 파일을 옮겼으면 그 이름이 있다. */
type Loaded = { settings: RawSettings; damaged?: string };
/** `~/.zxt/themes/*.json` 원문이다. 읽지 못한 파일은 `error`가 있다. */
export type ThemeFile = { file: string; text?: string; error?: string };

let current: RawSettings = {};
let themeFiles: ThemeFile[] = [];
let damaged = "";
let started = false;
let ready: Promise<void> = Promise.resolve();
const listeners = new Set<() => void>();

function publish(loaded: Loaded) {
  const next = loaded?.settings;
  if (typeof next !== "object" || next === null) return;
  const moved = !!loaded.damaged && loaded.damaged !== damaged;
  if (moved) damaged = loaded.damaged!;
  if (!moved && JSON.stringify(next) === JSON.stringify(current)) return;
  current = next;
  for (const listener of listeners) listener();
}

function publishThemes(next: ThemeFile[]) {
  if (!Array.isArray(next) || JSON.stringify(next) === JSON.stringify(themeFiles)) return;
  themeFiles = next;
  for (const listener of listeners) listener();
}

// 설정 파일은 직접 편집할 수 있으므로 창이 포커스를 얻을 때 다시 읽는다.
function start() {
  if (started || !isTauri()) return;
  started = true;
  const reload = () => Promise.all([
    invoke<Loaded>("settings_get").then(publish, () => {}),
    invoke<ThemeFile[]>("settings_themes").then(publishThemes, () => {}),
  ]).then(() => {});
  ready = reload();
  void listen<Loaded>("settings-changed", event => publish(event.payload));
  window.addEventListener("focus", () => void reload());
}

/** 첫 설정 읽기가 끝나면 이행한다. 읽기에 실패해도 기본값으로 이행한다. */
export function loadSettings() {
  start();
  return ready;
}

export function subscribeSettings(listener: () => void) {
  start();
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useSettings(): RawSettings {
  return useSyncExternalStore(subscribeSettings, getSettings);
}

export const getSettings = () => current;
export const getThemeFiles = () => themeFiles;

export function useThemeFiles(): ThemeFile[] {
  return useSyncExternalStore(subscribeSettings, getThemeFiles);
}

/** 이번 실행에서 마지막으로 옮긴 손상 설정 파일 이름이다. 없으면 빈 문자열이다. */
export function useDamagedSettings(): string {
  return useSyncExternalStore(subscribeSettings, () => damaged);
}

export function useTerminalSettings(): TerminalSettings {
  const raw = useSettings();
  return useMemo(() => terminalSettings(raw), [raw]);
}

/**
 * 삭제에 성공한 대상의 `profiles.<id>` 항목(모양, 금고 연결 등) 전체를 지운다. 다른 대상의 항목은 그대로 둔다.
 * 연결 목록과의 차이로 추론하지 않는다. 연결 파일이 없거나 다른 PC와 설정을 공유할 때 살아 있는 대상의 항목이 지워진다.
 */
export function forgetProfiles(targetIds: readonly string[]) {
  if (targetIds.length) void updateSettings({ profiles: Object.fromEntries(targetIds.map(id => [id, null])) }).catch(() => {});
}

/** JSON Merge Patch로 바꾼다. 값을 `null`로 보내면 키를 지워 기본값으로 되돌린다. */
export async function updateSettings(patch: RawSettings) {
  publish(await invoke<Loaded>("settings_update", { patch }));
}

const FONT_CANDIDATES = [
  "Cascadia Mono", "Cascadia Code", "Consolas", "D2Coding", "NanumGothicCoding", "JetBrains Mono", "Fira Code", "Fira Mono",
  "Source Code Pro", "Hack", "Iosevka", "IBM Plex Mono", "Roboto Mono", "Ubuntu Mono", "DejaVu Sans Mono", "Liberation Mono",
  "Noto Sans Mono", "Menlo", "Monaco", "SF Mono", "Lucida Console", "Courier New", "Malgun Gothic",
];

/** 후보 중 설치된 폰트다. 기본 글꼴과 글자 폭이 다르면 설치된 것으로 본다. */
export function installedFonts(): string[] {
  const context = document.createElement("canvas").getContext("2d");
  if (typeof context?.measureText !== "function") return [];
  const width = (font: string) => {
    context.font = `32px ${font}`;
    return context.measureText("mmmmmmmmmmlli0O한글").width;
  };
  const fallbacks = ["monospace", "serif", "sans-serif"].map(font => [font, width(font)] as const);
  return FONT_CANDIDATES.filter(name => fallbacks.some(([font, base]) => width(`"${name}", ${font}`) !== base));
}
