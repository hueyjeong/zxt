import { expect, it } from "vitest";
import { TERMINAL_DEFAULTS } from "../settings/settings";
import { BUILT_IN_THEMES, ZXT_DARK, ZXT_LIGHT } from "../settings/theme";
import { staleProfiles, terminalAppearance } from "./appearance";

it("프로필 값 > 전역 값 > 기본값 순서로 정하고 형식이 틀리거나 없는 테마는 다음 순서로 넘어간다", () => {
  const raw = {
    theme: "zxt-light",
    terminal: { fontSize: 16, lineHeight: 1.3 },
    profiles: {
      a: { appearance: { fontSize: 18, fontFamily: "Hack", theme: "zxt-dark" } },
      b: { appearance: { fontSize: 99, theme: "gone.json" } },
    },
  };
  expect(terminalAppearance(raw, BUILT_IN_THEMES, "a")).toMatchObject({ fontSize: 18, fontFamily: "Hack", lineHeight: 1.3, theme: ZXT_DARK.terminal });
  expect(terminalAppearance(raw, BUILT_IN_THEMES, "b")).toMatchObject({ fontSize: 16, fontFamily: TERMINAL_DEFAULTS.fontFamily, theme: ZXT_LIGHT.terminal });
  expect(terminalAppearance(raw, BUILT_IN_THEMES)).toMatchObject({ fontSize: 16, theme: ZXT_LIGHT.terminal });
  expect(terminalAppearance({}, BUILT_IN_THEMES, "a")).toEqual({ ...TERMINAL_DEFAULTS, theme: ZXT_DARK.terminal });
});

it("저장된 대상 목록에 없는 프로필 항목만 지우는 패치를 만든다", () => {
  const raw = { profiles: { a: { appearance: { fontSize: 18 } }, gone: { appearance: { fontSize: 12 } } }, other: 1 };
  expect(staleProfiles(raw, ["a", "b"])).toEqual({ profiles: { gone: null } });
  expect(staleProfiles(raw, ["a", "gone"])).toBeNull();
  expect(staleProfiles({}, [])).toBeNull();
});
