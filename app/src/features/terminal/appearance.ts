import type { ITheme } from "@xterm/xterm";
import { useMemo } from "react";
import {
  getSettings, section, terminalSettings, updateSettings, useSettings, validFontSize, type RawSettings, type TerminalSettings,
} from "../settings/settings";
import { findTheme, useThemes, type Theme } from "../settings/theme";

export type TerminalAppearance = TerminalSettings & { theme: ITheme };

/** `profiles.<targetId>.appearance { theme?, fontFamily?, fontSize? }` 원문이다. */
export const profileAppearance = (raw: RawSettings, targetId?: string) =>
  targetId ? section(section(section(raw, "profiles"), targetId), "appearance") : {};

/** 프로필 값 → 전역 값 → 기본값 순서로 정한다. 형식이 맞지 않거나 없는 테마는 다음 순서의 값을 쓴다. */
export function terminalAppearance(raw: RawSettings, themes: readonly Theme[], targetId?: string): TerminalAppearance {
  const global = terminalSettings(raw);
  const profile = profileAppearance(raw, targetId);
  return {
    ...global,
    fontFamily: typeof profile.fontFamily === "string" && profile.fontFamily.trim() ? profile.fontFamily : global.fontFamily,
    fontSize: validFontSize(profile.fontSize) ? profile.fontSize : global.fontSize,
    theme: findTheme(themes, profile.theme, raw.theme).terminal,
  };
}

export function useTerminalAppearance(targetId?: string): TerminalAppearance {
  const raw = useSettings();
  const { themes } = useThemes();
  return useMemo(() => terminalAppearance(raw, themes, targetId), [raw, themes, targetId]);
}

/** 저장된 대상 목록에 없는 `profiles` 항목을 지우는 패치다. 지울 것이 없으면 null이다. */
export function staleProfiles(raw: RawSettings, targetIds: readonly string[]): RawSettings | null {
  const keep = new Set(targetIds);
  const stale = Object.keys(section(raw, "profiles")).filter(id => !keep.has(id));
  return stale.length ? { profiles: Object.fromEntries(stale.map(id => [id, null])) } : null;
}

/** 연결 목록을 읽은 뒤 지워진 대상의 모양 설정을 정리한다. */
export function pruneProfileAppearance(targetIds: readonly string[]) {
  const patch = staleProfiles(getSettings(), targetIds);
  if (patch) void updateSettings(patch).catch(() => {});
}
