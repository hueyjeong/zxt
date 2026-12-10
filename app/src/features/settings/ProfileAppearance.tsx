import { useId, useMemo, useState } from "react";
import { profileAppearance } from "../terminal/appearance";
import "./settings.css";
import { FONT_SIZE, installedFonts, section, terminalSettings, updateSettings, useSettings, validFontSize } from "./settings";
import { appTheme, useThemes } from "./theme";

type Typed = "fontFamily" | "fontSize";

/** 저장된 대상 하나의 모양(`profiles.<targetId>.appearance`)이다. 바꾸면 바로 저장하고, 비우면 전역 값을 쓴다. */
export function ProfileAppearance({ targetId }: { targetId: string }) {
  const raw = useSettings();
  const { themes } = useThemes();
  const profile = profileAppearance(raw, targetId);
  const global = terminalSettings(raw);
  const fonts = useMemo(installedFonts, []);
  const fontListId = useId();
  const [drafts, setDrafts] = useState<Partial<Record<Typed, string>>>({});
  const [error, setError] = useState("");

  const set = (key: Typed | "theme", value: unknown) => {
    setError("");
    updateSettings({ profiles: { [targetId]: { appearance: { [key]: value } } } }).catch(reason => setError(String(reason)));
  };
  const text = (key: Typed) => drafts[key] ?? (profile[key] === undefined ? "" : String(profile[key]));
  const commit = (key: Typed) => {
    const value = drafts[key]?.trim();
    setDrafts(({ [key]: _, ...rest }) => rest);
    if (value === undefined) return;
    const next = !value ? null : key === "fontSize" ? Number(value) : value;
    if (key === "fontSize" && next !== null && !validFontSize(next)) return;
    if (next !== (profile[key] ?? null)) set(key, next);
  };
  const typed = (key: Typed) => ({
    value: text(key),
    onChange: (e: { target: { value: string } }) => setDrafts(current => ({ ...current, [key]: e.target.value })),
    onBlur: () => commit(key),
    // 세션 편집 창의 저장(submit)으로 이어지지 않게 Enter를 여기서 확정한다.
    onKeyDown: (e: { key: string; preventDefault(): void }) => { if (e.key === "Enter") { e.preventDefault(); commit(key); } },
  });
  const reset = (key: Typed | "theme") => {
    if (key !== "theme") setDrafts(({ [key]: _, ...rest }) => rest);
    set(key, null);
  };
  const resetButton = (key: Typed | "theme", label: string) =>
    <button type="button" aria-label={`${label} 기본값`} disabled={!(key in profile)} onClick={() => reset(key)}>기본값</button>;
  const theme = typeof profile.theme === "string" && themes.some(t => t.id === profile.theme) ? profile.theme : "";
  const sizeText = text("fontSize").trim();
  const badSize = !!sizeText && !validFontSize(Number(sizeText));

  return <fieldset className="profile-appearance">
    <legend>모양</legend>
    <div className="settings-row">
      <label>테마<select className="ui-field" value={theme} onChange={e => set("theme", e.target.value || null)}>
        <option value="">전역 설정 ({appTheme(raw, themes).name})</option>
        {themes.map(t => <option key={t.id} value={t.id}>{t.name}</option>)}
      </select></label>
      {resetButton("theme", "테마")}
    </div>
    <div className="settings-row">
      <label>폰트<input className="ui-field" list={fontListId} placeholder={global.fontFamily} {...typed("fontFamily")} /></label>
      <datalist id={fontListId}>{fonts.map(font => <option key={font} value={font} />)}</datalist>
      {resetButton("fontFamily", "폰트")}
    </div>
    <div className="settings-row">
      <label>크기<input className="ui-field" type="number" min={FONT_SIZE.min} max={FONT_SIZE.max} step={1}
        placeholder={String(global.fontSize)} aria-invalid={badSize} {...typed("fontSize")} /></label>
      {resetButton("fontSize", "크기")}
      {badSize && <span className="settings-invalid">{FONT_SIZE.min}~{FONT_SIZE.max}</span>}
    </div>
    {error && <p role="alert">{error}</p>}
  </fieldset>;
}

/** 대상의 셸(`profiles.<targetId>.shell`)이다. AI 권한 판정과 메인 터미널 실행이 쓴다. 비우면 로컬은 기본 셸, 원격은 POSIX로 추정한다. */
export function ProfileShell({ targetId }: { targetId: string }) {
  const profile = section(useSettings(), "profiles")[targetId];
  const shell = profile && typeof profile === "object" ? (profile as Record<string, unknown>).shell : undefined;
  const [error, setError] = useState("");
  return <div className="settings-row">
    <label>셸<select className="ui-field" value={shell === "posix" || shell === "powershell" || shell === "none" ? shell : ""} onChange={e => {
      setError("");
      updateSettings({ profiles: { [targetId]: { shell: e.target.value || null } } }).catch(reason => setError(String(reason)));
    }}>
      <option value="">미지정</option>
      <option value="posix">POSIX</option>
      <option value="powershell">PowerShell</option>
      <option value="none">기타</option>
    </select></label>
    {error && <p role="alert">{error}</p>}
  </div>;
}
