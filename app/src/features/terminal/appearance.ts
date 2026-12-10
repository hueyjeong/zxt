import type { ITheme } from "@xterm/xterm";
import { useMemo } from "react";
import { section, terminalSettings, useSettings, validFontSize, type RawSettings, type TerminalSettings } from "../settings/settings";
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
