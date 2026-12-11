import type { ITheme } from "@xterm/xterm";
import { useMemo } from "react";
import { getSettings, getThemeFiles, subscribeSettings, useSettings, useThemeFiles, type RawSettings, type ThemeFile } from "./settings";

/** 앱 CSS 변수 이름(`--` 뺀 것)이다. 값은 `ui/tokens.css`의 기본값을 덮어쓴다. */
const UI_KEYS = [
  "bg-app", "bg-chrome", "bg-panel", "bg-elevated", "bg-input", "bg-hover", "bg-active", "border", "border-strong",
  "text", "text-muted", "text-faint", "accent", "accent-strong", "accent-fg", "danger", "warning", "info",
  "proto-local", "proto-ssh", "proto-ssm", "proto-s3", "proto-rdp", "proto-vnc", "proto-tunnel", "proto-editor",
] as const;
type UiKey = (typeof UI_KEYS)[number];
const ANSI = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"] as const;
type TerminalKey = "background" | "foreground" | "cursor" | "cursorAccent" | "selectionBackground"
  | (typeof ANSI)[number] | `bright${Capitalize<(typeof ANSI)[number]>}`;
const TERMINAL_KEYS: readonly TerminalKey[] = ["background", "foreground", "cursor", "cursorAccent", "selectionBackground",
  ...ANSI, ...ANSI.map(color => `bright${color[0].toUpperCase()}${color.slice(1)}` as TerminalKey)];

export type Theme = {
  id: string;
  name: string;
  type: "dark" | "light";
  ui: Record<UiKey, string>;
  terminal: Required<Pick<ITheme, TerminalKey>>;
  /** Monaco `colors`다. */
  editor: Record<string, string>;
};

// ui/tokens.css의 값과 같다.
export const ZXT_DARK: Theme = {
  id: "zxt-dark", name: "ZXT Dark", type: "dark",
  ui: {
    "bg-app": "#0f1417", "bg-chrome": "#151b1f", "bg-panel": "#182024", "bg-elevated": "#20292e", "bg-input": "#11171a",
    "bg-hover": "#263035", "bg-active": "#2c393e", border: "#29343a", "border-strong": "#3a474e",
    text: "#dbe4e0", "text-muted": "#8f9e99", "text-faint": "#66746f",
    accent: "#5fd1a8", "accent-strong": "#7fe0bc", "accent-fg": "#08130f", danger: "#f07a6e", warning: "#e8b85c", info: "#6cb6ff",
    "proto-local": "#a7b5b0", "proto-ssh": "#6cb6ff", "proto-ssm": "#f2a33a", "proto-s3": "#69c47a", "proto-rdp": "#8aa4ff",
    "proto-vnc": "#c792ea", "proto-tunnel": "#e0c36c", "proto-editor": "#c9b8ff",
  },
  terminal: {
    background: "#0f1417", foreground: "#dbe4e0", cursor: "#5fd1a8", cursorAccent: "#0f1417", selectionBackground: "#2f4a44",
    black: "#1b2226", red: "#f07a6e", green: "#7fcf8f", yellow: "#e8b85c", blue: "#6cb6ff", magenta: "#c792ea", cyan: "#5fd1c8", white: "#c9d3cf",
    brightBlack: "#5d6b67", brightRed: "#ff9b90", brightGreen: "#a3e6b0", brightYellow: "#f5d08a",
    brightBlue: "#94caff", brightMagenta: "#dcb1f5", brightCyan: "#8ce6df", brightWhite: "#f2f6f4",
  },
  editor: {
    "editor.background": "#0f1417", "editorGutter.background": "#0f1417", "editor.foreground": "#dbe4e0",
    "editorLineNumber.foreground": "#4d5a56", "editorLineNumber.activeForeground": "#8f9e99",
    "editor.lineHighlightBackground": "#151c20", "editor.selectionBackground": "#2f4a44",
    "editorCursor.foreground": "#5fd1a8", "editorWidget.background": "#20292e", "editorWidget.border": "#3a474e",
  },
};

export const ZXT_LIGHT: Theme = {
  id: "zxt-light", name: "ZXT Light", type: "light",
  ui: {
    "bg-app": "#f7f9f8", "bg-chrome": "#eef2f0", "bg-panel": "#f2f5f4", "bg-elevated": "#ffffff", "bg-input": "#ffffff",
    "bg-hover": "#e4eae7", "bg-active": "#d9e2de", border: "#d5ddda", "border-strong": "#bcc8c3",
    text: "#1c2622", "text-muted": "#55635e", "text-faint": "#7d8a85",
    accent: "#138a63", "accent-strong": "#0f7353", "accent-fg": "#ffffff", danger: "#c8463a", warning: "#a86e00", info: "#1f6fc9",
    "proto-local": "#6b7a75", "proto-ssh": "#1f6fc9", "proto-ssm": "#b86a00", "proto-s3": "#2e8b45", "proto-rdp": "#4a63d6",
    "proto-vnc": "#8b4fc0", "proto-tunnel": "#9a7b10", "proto-editor": "#6d55c9",
  },
  terminal: {
    background: "#f7f9f8", foreground: "#1c2622", cursor: "#138a63", cursorAccent: "#f7f9f8", selectionBackground: "#c5e3d7",
    black: "#1c2622", red: "#c8463a", green: "#2e8b45", yellow: "#a86e00", blue: "#1f6fc9", magenta: "#8b4fc0", cyan: "#13808a", white: "#8f9e99",
    brightBlack: "#55635e", brightRed: "#e0574a", brightGreen: "#3aa457", brightYellow: "#c28600",
    brightBlue: "#3b86e0", brightMagenta: "#a565d6", brightCyan: "#1a9aa6", brightWhite: "#b9c4c0",
  },
  editor: {
    "editor.background": "#f7f9f8", "editorGutter.background": "#f7f9f8", "editor.foreground": "#1c2622",
    "editorLineNumber.foreground": "#9aa6a1", "editorLineNumber.activeForeground": "#55635e",
    "editor.lineHighlightBackground": "#eef2f0", "editor.selectionBackground": "#c5e3d7",
    "editorCursor.foreground": "#138a63", "editorWidget.background": "#ffffff", "editorWidget.border": "#bcc8c3",
  },
};

export const BUILT_IN_THEMES = [ZXT_DARK, ZXT_LIGHT] as const;

/** 주석(`//`, `/* *\/`)과 끝 쉼표, BOM이 있는 JSON(VS Code 테마 형식)을 읽는다. */
export function parseJsonc(text: string): unknown {
  let out = "";
  // 아직 값이 뒤따르지 않은 마지막 쉼표의 위치다. 닫는 괄호를 만나면 지운다.
  let comma = -1;
  for (let i = text.charCodeAt(0) === 0xfeff ? 1 : 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      const start = i;
      for (i++; i < text.length && text[i] !== '"'; i++) if (text[i] === "\\") i++;
      out += text.slice(start, i + 1);
      comma = -1;
    } else if (c === "/" && text[i + 1] === "/") {
      while (i + 1 < text.length && text[i + 1] !== "\n") i++;
    } else if (c === "/" && text[i + 1] === "*") {
      const end = text.indexOf("*/", i + 2);
      i = end < 0 ? text.length : end + 1;
      out += " ";
    } else {
      if ((c === "}" || c === "]") && comma >= 0) out = out.slice(0, comma) + out.slice(comma + 1);
      if (c === ",") comma = out.length;
      else if (c.trim()) comma = -1;
      out += c;
    }
  }
  return JSON.parse(out);
}

const HEX = /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const color = (value: unknown): string | undefined => typeof value === "string" && HEX.test(value.trim()) ? value.trim() : undefined;
const record = (value: unknown): Record<string, unknown> =>
  value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
const first = (colors: Record<string, unknown>, keys: readonly string[]) => keys.map(key => color(colors[key])).find(Boolean);

// VS Code 색 키 → 앱 CSS 변수. 앞에 있는 키가 우선이다.
const VSCODE_UI: Partial<Record<UiKey, readonly string[]>> = {
  "bg-app": ["editor.background"],
  "bg-chrome": ["titleBar.activeBackground", "sideBarSectionHeader.background", "sideBar.background"],
  "bg-panel": ["sideBar.background"],
  "bg-elevated": ["editorWidget.background", "dropdown.background"],
  "bg-input": ["input.background"],
  "bg-hover": ["list.hoverBackground"],
  "bg-active": ["list.activeSelectionBackground", "list.inactiveSelectionBackground"],
  border: ["sideBar.border", "panel.border", "editorGroup.border"],
  "border-strong": ["editorWidget.border", "dropdown.border", "input.border"],
  text: ["editor.foreground", "foreground"],
  "text-muted": ["sideBar.foreground", "descriptionForeground"],
  "text-faint": ["editorLineNumber.foreground", "disabledForeground"],
  accent: ["focusBorder", "button.background"],
  "accent-strong": ["button.hoverBackground"],
  "accent-fg": ["button.foreground"],
  danger: ["errorForeground", "editorError.foreground"],
  warning: ["editorWarning.foreground"],
  info: ["editorInfo.foreground"],
};
const VSCODE_TERMINAL: Partial<Record<TerminalKey, readonly string[]>> = {
  background: ["terminal.background", "editor.background"],
  foreground: ["terminal.foreground", "editor.foreground"],
  cursor: ["terminalCursor.foreground", "editorCursor.foreground"],
  cursorAccent: ["terminalCursor.background", "terminal.background", "editor.background"],
  selectionBackground: ["terminal.selectionBackground", "editor.selectionBackground"],
};
// 나머지 16색은 `terminal.ansiRed`, `terminal.ansiBrightRed` 꼴이다.
const vscodeTerminal = (key: TerminalKey) => VSCODE_TERMINAL[key] ?? [`terminal.ansi${key[0].toUpperCase()}${key.slice(1)}`];

function pick<K extends string>(keys: readonly K[], base: Record<K, string>, value: (key: K) => string | undefined) {
  return Object.fromEntries(keys.map(key => [key, value(key) ?? base[key]])) as Record<K, string>;
}

/**
 * ZXT 형식 `{ name, type, ui, terminal, editor }`이나 VS Code 색 테마 JSON을 테마로 옮긴다.
 * 대응이 없는 값과 형식이 맞지 않는 색은 같은 종류(다크·라이트)의 내장 테마 값을 쓴다.
 */
export function themeFromJson(json: unknown, id: string, fallbackName = id): Theme {
  const source = record(json);
  const type = source.type === "light" || source.type === "hcLight" ? "light" : "dark";
  const base = type === "light" ? ZXT_LIGHT : ZXT_DARK;
  const name = typeof source.name === "string" && source.name.trim() ? source.name.trim() : fallbackName;
  const native = !("colors" in source) && ("ui" in source || "terminal" in source);
  if (native) {
    const ui = record(source.ui), terminal = record(source.terminal);
    return {
      id, name, type,
      ui: pick(UI_KEYS, base.ui, key => color(ui[key])),
      terminal: pick(TERMINAL_KEYS, base.terminal, key => color(terminal[key])),
      editor: { ...base.editor, ...editorColors(record(source.editor)) },
    };
  }
  const colors = record(source.colors);
  return {
    id, name, type,
    ui: pick(UI_KEYS, base.ui, key => first(colors, VSCODE_UI[key] ?? [])),
    terminal: pick(TERMINAL_KEYS, base.terminal, key => first(colors, vscodeTerminal(key))),
    editor: { ...base.editor, ...editorColors(colors) },
  };
}

function editorColors(colors: Record<string, unknown>) {
  return Object.fromEntries(Object.entries(colors).flatMap(([key, value]) => {
    const hex = key.startsWith("editor") ? color(value) : undefined;
    return hex ? [[key, hex]] : [];
  }));
}

export type ThemeList = { themes: readonly Theme[]; errors: readonly string[] };

/** 내장 테마와 사용자 테마 파일 목록이다. id는 파일 이름이다. 읽거나 해석하지 못한 파일은 `errors`에 둔다. */
export function themeList(files: readonly ThemeFile[]): ThemeList {
  const themes: Theme[] = [...BUILT_IN_THEMES];
  const errors: string[] = [];
  for (const { file, text, error } of files) {
    if (text === undefined) { errors.push(`${file}: ${error ?? "읽을 수 없음"}`); continue; }
    try {
      const theme = themeFromJson(parseJsonc(text), file, file.replace(/\.json$/i, ""));
      // 이름이 겹치면 선택지에서 구분되도록 파일 이름을 붙인다.
      if (themes.some(t => t.name === theme.name)) theme.name = `${theme.name} (${file})`;
      themes.push(theme);
    } catch (reason) {
      errors.push(`${file}: ${reason instanceof Error ? reason.message : String(reason)}`);
    }
  }
  return { themes, errors };
}

/** 없는 id는 다음 후보로 넘어가고, 모두 없으면 ZXT Dark다. */
export function findTheme(themes: readonly Theme[], ...ids: unknown[]): Theme {
  for (const id of ids) {
    const theme = typeof id === "string" ? themes.find(t => t.id === id) : undefined;
    if (theme) return theme;
  }
  return ZXT_DARK;
}

/** 전역 테마다. `settings.json`의 `theme`에 테마 id를 둔다. */
export const appTheme = (raw: RawSettings, themes: readonly Theme[]) => findTheme(themes, raw.theme);

// `ui/tokens.css`의 반투명 강조색은 테마 색에서 만든다.
const soft = (hex: string) => {
  const digits = hex.slice(1);
  const full = digits.length <= 4 ? [...digits.slice(0, 3)].map(d => d + d).join("") : digits.slice(0, 6);
  return `#${full}24`;
};

/** `:root`에 쓸 CSS 변수 맵과 `color-scheme`이다. */
export function themeStyle(theme: Theme): { variables: Record<string, string>; colorScheme: "dark" | "light" } {
  const variables = Object.fromEntries(UI_KEYS.map(key => [`--${key}`, theme.ui[key]]));
  variables["--accent-soft"] = soft(theme.ui.accent);
  variables["--danger-soft"] = soft(theme.ui.danger);
  return { variables, colorScheme: theme.type };
}

export function applyTheme(theme: Theme, root: HTMLElement = document.documentElement) {
  const { variables, colorScheme } = themeStyle(theme);
  for (const [name, value] of Object.entries(variables)) root.style.setProperty(name, value);
  root.style.colorScheme = colorScheme;
}

let cached: { files: readonly ThemeFile[]; list: ThemeList } | undefined;
const cachedList = (files: readonly ThemeFile[]) => {
  if (cached?.files !== files) cached = { files, list: themeList(files) };
  return cached.list;
};

/** 설정이나 테마 파일이 바뀔 때마다 전역 테마를 문서에 적용한다. */
export function syncAppTheme() {
  const apply = () => applyTheme(appTheme(getSettings(), cachedList(getThemeFiles()).themes));
  apply();
  subscribeSettings(apply);
}

export function useThemes(): ThemeList {
  return cachedList(useThemeFiles());
}

export function useAppTheme(): Theme {
  const raw = useSettings();
  const { themes } = useThemes();
  return useMemo(() => appTheme(raw, themes), [raw, themes]);
}
