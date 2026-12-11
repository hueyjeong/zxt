import { useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import "../ai/ai.css";
import "./settings.css";
import {
  CURSOR_STYLES, FONT_SIZE, LINE_HEIGHT, installedFonts, terminalOverrides, updateSettings, useDamagedSettings, useSettings, useTerminalSettings,
  validFontSize, validLineHeight, type RawSettings, type TerminalSettings,
} from "./settings";
import { AgentPanel } from "./AgentPanel";
import { McpPanel } from "./McpPanel";
import { PermissionsPanel } from "./PermissionsPanel";
import { TransferPanel } from "./TransferPanel";
import { appTheme, useThemes } from "./theme";

/** `setBusy(true)`인 동안 창 닫기와 탭 전환을 막는다. 진행 결과를 잃지 않게 한다. */
type PanelProps = { save(patch: RawSettings): void; close(): void; setBusy(busy: boolean): void };
// 뒤 작업은 이 목록에 탭을 한 줄씩 더한다.
const TABS: readonly { id: string; label: string; Panel(props: PanelProps): ReactNode }[] = [
  { id: "appearance", label: "모양", Panel: AppearancePanel },
  { id: "agent", label: "지침·스킬", Panel: AgentPanel },
  { id: "mcp", label: "MCP", Panel: McpPanel },
  { id: "permissions", label: "권한", Panel: PermissionsPanel },
  { id: "transfer", label: "내보내기·가져오기", Panel: TransferPanel },
];

export function SettingsDialog({ onClose, initialTab }: { onClose(): void; initialTab?: string }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [tab, setTab] = useState(initialTab ?? TABS[0].id);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const damaged = useDamagedSettings();
  const { Panel } = TABS.find(t => t.id === tab) ?? TABS[0];

  useLayoutEffect(() => {
    const modal = dialog.current!;
    modal.showModal();
    return () => modal.close();
  }, []);

  function save(patch: RawSettings) {
    setError("");
    updateSettings(patch).catch(reason => setError(String(reason)));
  }

  return <dialog className="ai-settings" aria-label="설정" ref={dialog} onCancel={event => { event.preventDefault(); if (!busy) onClose(); }}>
    <header><h2>설정</h2><button type="button" disabled={busy} onClick={onClose}>닫기</button></header>
    {damaged && <p role="alert">settings.json 손상: {damaged}(으)로 옮김</p>}
    {error && <p role="alert">{error}</p>}
    <div className="ai-settings-body">
      <nav className="ai-settings-providers" aria-label="설정 분류">
        <ul>
          {TABS.map(t => <li key={t.id}>
            <button type="button" aria-current={t.id === tab || undefined} disabled={busy && t.id !== tab} onClick={() => setTab(t.id)}><span>{t.label}</span></button>
          </li>)}
        </ul>
      </nav>
      <section className="ai-settings-detail" aria-label={TABS.find(t => t.id === tab)?.label}>
        <Panel save={save} close={onClose} setBusy={setBusy} />
      </section>
    </div>
  </dialog>;
}

function AppearancePanel({ save }: PanelProps) {
  const raw = useSettings();
  const terminal = useTerminalSettings();
  const overrides = terminalOverrides(raw);
  const { themes, errors } = useThemes();
  const fonts = useMemo(installedFonts, []);
  const fontListId = useId();
  const [drafts, setDrafts] = useState<Partial<Record<keyof TerminalSettings, string>>>({});
  const set = (key: keyof TerminalSettings, value: unknown) => save({ terminal: { [key]: value } });
  const reset = (key: keyof TerminalSettings) => {
    setDrafts(({ [key]: _, ...rest }) => rest);
    set(key, null);
  };
  const draft = (key: keyof TerminalSettings) => drafts[key] ?? String(terminal[key]);
  type Typed = "fontFamily" | "fontSize" | "lineHeight";
  // 입력칸은 blur나 Enter에서 확정한다. 범위 밖 값은 버리고 저장된 값으로 돌아간다.
  const commit = (key: Typed) => {
    const text = drafts[key]?.trim();
    setDrafts(({ [key]: _, ...rest }) => rest);
    if (!text) return;
    const value = key === "fontFamily" ? text : Number(text);
    const valid = key === "fontSize" ? validFontSize(value) : key === "lineHeight" ? validLineHeight(value) : true;
    if (valid && value !== terminal[key]) set(key, value);
  };
  const typed = (key: Typed) => ({
    value: draft(key),
    onChange: (e: { target: { value: string } }) => setDrafts(current => ({ ...current, [key]: e.target.value })),
    onBlur: () => commit(key),
    onKeyDown: (e: { key: string; preventDefault(): void }) => { if (e.key === "Enter") { e.preventDefault(); commit(key); } },
  });
  const row = (key: keyof TerminalSettings, label: string, control: ReactNode, invalid?: string) =>
    <div className="settings-row" key={key}>
      <label>{label}{control}</label>
      <button type="button" aria-label={`${label} 기본값`} disabled={!(key in overrides) && drafts[key] === undefined}
        onClick={() => reset(key)}>기본값</button>
      {invalid && <span className="settings-invalid">{invalid}</span>}
    </div>;
  const sizeText = draft("fontSize");
  const lineText = draft("lineHeight");
  const badSize = !validFontSize(Number(sizeText));
  const badLine = !validLineHeight(Number(lineText));

  return <>
    <h3>테마</h3>
    <div className="settings-row">
      <label>테마<select className="ui-field" value={appTheme(raw, themes).id} onChange={e => save({ theme: e.target.value })}>
        {themes.map(t => <option key={t.id} value={t.id}>{t.name}</option>)}
      </select></label>
      <button type="button" aria-label="테마 기본값" disabled={!("theme" in raw)} onClick={() => save({ theme: null })}>기본값</button>
    </div>
    {errors.map(error => <p role="alert" key={error}>테마 파일 오류: {error}</p>)}
    <h3>터미널</h3>
    {row("fontFamily", "폰트", <>
      <input className="ui-field" list={fontListId} {...typed("fontFamily")} />
      <datalist id={fontListId}>{fonts.map(font => <option key={font} value={font} />)}</datalist>
    </>)}
    {row("fontSize", "크기", <input className="ui-field" type="number" min={FONT_SIZE.min} max={FONT_SIZE.max} step={1}
      {...typed("fontSize")} aria-invalid={badSize} />, badSize ? `${FONT_SIZE.min}~${FONT_SIZE.max}` : undefined)}
    {row("lineHeight", "줄 간격", <input className="ui-field" type="number" min={LINE_HEIGHT.min} max={LINE_HEIGHT.max} step={0.05}
      {...typed("lineHeight")} aria-invalid={badLine} />, badLine ? `${LINE_HEIGHT.min}~${LINE_HEIGHT.max}` : undefined)}
    {row("cursorStyle", "커서 모양", <select className="ui-field" value={terminal.cursorStyle} onChange={e => set("cursorStyle", e.target.value)}>
      {Object.entries(CURSOR_STYLES).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
    </select>)}
    {row("cursorBlink", "커서 깜박임", <input type="checkbox" checked={terminal.cursorBlink} onChange={e => set("cursorBlink", e.target.checked)} />)}
  </>;
}
