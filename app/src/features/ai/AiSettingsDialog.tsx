import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { parseWindow, shortTokens } from "./contextTokens";
import { ModelBadges } from "./ModelPicker";
import { providerKinds, settingsIpc, type ListedModel, type ModelEdit, type ProviderDraft, type Settings } from "./settingsIpc";

type Provider = Settings["providers"][number];
type Adding = { query: string; listed?: ListedModel[]; checked: Set<string>; id: string; window: string; windowTouched: boolean };
const WINDOW_RANGE = "1~100,000,000 토큰 (정수, K, M)";

function matches(query: string, id: string) {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  return words.every(word => id.toLowerCase().includes(word));
}

export function AiSettingsDialog({ onClose }: { onClose(): void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [settings, setSettings] = useState<Settings>();
  const [id, setId] = useState("");
  const [draft, setDraft] = useState<ProviderDraft>();
  const [adding, setAdding] = useState<Adding>();
  const [windows, setWindows] = useState<Record<string, string>>({});
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const provider = settings?.providers.find(p => p.id === id);

  useLayoutEffect(() => {
    const modal = dialog.current!;
    modal.showModal();
    return () => modal.close();
  }, []);
  useEffect(() => {
    let active = true;
    void settingsIpc.load().then(data => {
      if (active) { setSettings(data); setId(data.selected?.providerId ?? data.providers[0]?.id ?? ""); }
    }, reason => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, []);

  async function run<T>(request: () => Promise<T>, done?: (data: T) => void) {
    setBusy(true);
    setError("");
    try {
      done?.(await request());
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(false); }
  }
  function change(request: () => Promise<Settings>, saved?: (data: Settings) => void) {
    return run(request, data => { setSettings(data); saved?.(data); });
  }
  function choose(next: string) {
    setId(next);
    setDraft(undefined);
    setAdding(undefined);
    setConfirmDelete(false);
    setWindows({});
    setError("");
  }
  function fetchList(target: Provider) {
    return run(() => settingsIpc.models(target.id), ({ models }) => setAdding(current => current && { ...current, listed: models }));
  }
  function startAdding(target: Provider) {
    setAdding({ query: "", checked: new Set(), id: "", window: "", windowTouched: false });
    void fetchList(target);
  }
  function forget(ids: string[]) {
    setWindows(current => {
      const next = { ...current };
      for (const model of ids) delete next[model];
      return next;
    });
  }
  function saveModels(target: Provider, models: ModelEdit[], remove: string[] = [], saved?: () => void) {
    return change(() => settingsIpc.editModels(target.id, models, remove), () => {
      forget([...models.map(m => m.id), ...remove]);
      saved?.();
    });
  }

  return <dialog className="ai-settings" aria-label="모델 설정" ref={dialog} onCancel={event => {
    event.preventDefault();
    if (!busy) onClose();
  }}>
    <header><h2>모델 설정</h2><button type="button" disabled={busy} onClick={onClose}>닫기</button></header>
    {error && <p role="alert">{error}</p>}
    {settings?.keyCleanupPending && <div className="ai-settings-row"><span role="status">이전 API 키 삭제 대기 중</span>
      <button type="button" disabled={busy} onClick={() => void change(settingsIpc.load, data => {
        if (!data.providers.some(p => p.id === id)) setId(data.selected?.providerId ?? data.providers[0]?.id ?? "");
      })}>키 정리 다시 시도</button></div>}
    {!settings && !error && <p role="status">불러오는 중</p>}
    {settings && <fieldset className="ai-settings-body" disabled={busy}>
      <nav className="ai-settings-providers" aria-label="프로바이더">
        <ul>
          {settings.providers.map(p => <li key={p.id}>
            <button type="button" aria-current={p.id === id || undefined} onClick={() => choose(p.id)}>
              <span>{p.name}</span><small>{providerKinds[p.kind]} · {p.models.length}</small>
            </button>
          </li>)}
        </ul>
        <button type="button" onClick={() => { choose(id); setDraft({ name: "", kind: "openai" }); }}>프로바이더 추가</button>
      </nav>
      <section className="ai-settings-detail">
        {draft ? <ProviderForm draft={draft} onChange={setDraft} onCancel={() => { setDraft(undefined); setError(""); }}
          onSubmit={() => void change(() => settingsIpc.saveProvider({ id: draft.id, name: draft.name.trim(), kind: draft.kind,
            ...(draft.kind === "compatible" && { baseUrl: draft.baseUrl?.trim() }) }), data => {
            setId(draft.id ?? data.providers.find(p => !settings.providers.some(old => old.id === p.id))?.id ?? "");
            setDraft(undefined);
          })} />
          : confirmDelete && provider ? <section aria-label="프로바이더 삭제">
            <p>{provider.name} 삭제</p><footer><button type="button" onClick={() => { setConfirmDelete(false); setError(""); }}>취소</button>
              <button type="button" onClick={() => void change(() => settingsIpc.deleteProvider(id), data => {
                setId(data.providers[0]?.id ?? ""); setConfirmDelete(false);
              })}>삭제 확인</button></footer>
          </section>
          : adding && provider ? <AddModels provider={provider} adding={adding} onChange={setAdding} onFetch={() => void fetchList(provider)}
            onCancel={() => { setAdding(undefined); setError(""); }}
            onSave={models => void saveModels(provider, models, [], () => setAdding(undefined))} />
          : provider ? <>
            <div className="ai-settings-row ai-settings-title"><h3>{provider.name}</h3>
              <button type="button" onClick={() => { setDraft({ id, name: provider.name, kind: provider.kind, baseUrl: provider.baseUrl }); setError(""); }}>편집</button>
              <button type="button" onClick={() => { setConfirmDelete(true); setError(""); }}>삭제</button></div>
            <dl className="ai-settings-facts">
              <dt>종류</dt><dd>{providerKinds[provider.kind]}</dd>
              <dt>URL</dt><dd>{provider.baseUrl}</dd>
              {provider.kind !== "ollama" && <><dt>API 키</dt><dd>
                <span>{provider.keySaved === null ? "확인 불가" : provider.keySaved ? "저장됨" : "없음"}</span>
                <button type="button" onClick={() => void change(() => settingsIpc.setKey(id, false))}>키 입력</button>
                {provider.keySaved && <button type="button" onClick={() => void change(() => settingsIpc.setKey(id, true))}>키 삭제</button>}
              </dd></>}
            </dl>
            <div className="ai-settings-row"><h3>모델 <small>{provider.models.length}</small></h3>
              <button type="button" onClick={() => startAdding(provider)}>모델 추가</button></div>
            <ul className="ai-model-list" aria-label="등록 모델">
              {provider.models.map(m => {
                const text = windows[m.id] ?? String(m.contextWindow);
                const tokens = parseWindow(text);
                const commit = () => {
                  if (tokens && tokens !== m.contextWindow) void saveModels(provider, [{ id: m.id, contextWindow: tokens, manual: true }]);
                  else if (tokens) forget([m.id]);
                };
                return <li key={m.id} className="ai-model-row">
                  <span className="ai-model-id" title={m.id}>{m.id}</span>
                  <ModelBadges info={m.info} />
                  <span className="ai-model-context">{shortTokens(m.contextWindow)}{m.manual && <small> 수동</small>}</span>
                  <input className="ui-field ai-model-window" aria-label={`${m.id} 컨텍스트 윈도우`} value={text} inputMode="numeric"
                    aria-invalid={!tokens} title={tokens ? undefined : WINDOW_RANGE}
                    onChange={e => setWindows(current => ({ ...current, [m.id]: e.target.value }))}
                    onBlur={commit} onKeyDown={e => { if (e.key === "Enter") { e.preventDefault(); commit(); } }} />
                  <button type="button" aria-label={`${m.id} 기본값`} disabled={!m.manual}
                    onClick={() => void saveModels(provider, [{ id: m.id, contextWindow: null, manual: false }])}>기본값</button>
                  <button type="button" aria-label={`${m.id} 제거`} onClick={() => void saveModels(provider, [], [m.id])}>제거</button>
                </li>;
              })}
            </ul>
          </>
          : <p role="status">프로바이더 없음</p>}
      </section>
    </fieldset>}
  </dialog>;
}

function ProviderForm({ draft, onChange, onCancel, onSubmit }: {
  draft: ProviderDraft; onChange(draft: ProviderDraft): void; onCancel(): void; onSubmit(): void;
}) {
  return <form aria-label={draft.id ? "프로바이더 편집" : "프로바이더 추가"} onSubmit={event => { event.preventDefault(); onSubmit(); }}>
    <label>이름<input className="ui-field" required value={draft.name} onChange={e => onChange({ ...draft, name: e.target.value })} /></label>
    <label>종류<select className="ui-field" value={draft.kind} onChange={e => onChange({ ...draft, kind: e.target.value as ProviderDraft["kind"], baseUrl: "" })}>
      {Object.entries(providerKinds).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
    </select></label>
    {draft.kind === "compatible" && <label>기본 URL<input className="ui-field" required type="url" value={draft.baseUrl ?? ""} onChange={e => onChange({ ...draft, baseUrl: e.target.value })} /></label>}
    <footer><button type="button" onClick={onCancel}>취소</button><button type="submit" disabled={!draft.name.trim()}>프로바이더 저장</button></footer>
  </form>;
}

function AddModels({ provider, adding, onChange, onFetch, onCancel, onSave }: {
  provider: Provider; adding: Adding; onChange(adding: Adding): void; onFetch(): void; onCancel(): void; onSave(models: ModelEdit[]): void;
}) {
  const registered = useMemo(() => new Set(provider.models.map(m => m.id)), [provider.models]);
  const visible = useMemo(() => adding.listed?.filter(m => matches(adding.query, m.id)) ?? [], [adding.listed, adding.query]);
  const windowErrorId = useId();
  const typed = adding.id.trim();
  const listedTyped = adding.listed?.find(m => m.id === typed);
  const tokens = adding.window.trim() ? parseWindow(adding.window) : null;
  const invalidWindow = !!adding.window.trim() && !tokens;
  const duplicate = registered.has(typed);
  const checked = [...adding.checked].filter(id => !registered.has(id));

  function toggle(id: string, on: boolean) {
    const next = new Set(adding.checked);
    if (on) next.add(id); else next.delete(id);
    onChange({ ...adding, checked: next });
  }
  function typeId(value: string) {
    const listed = adding.listed?.find(m => m.id === value.trim());
    onChange({ ...adding, id: value, ...(!adding.windowTouched && { window: listed ? String(listed.contextWindow) : "" }) });
  }
  function direct(): ModelEdit | undefined {
    if (!typed || duplicate || invalidWindow) return;
    if (!tokens) return { id: typed, contextWindow: listedTyped?.contextWindow ?? null, manual: false };
    return { id: typed, contextWindow: tokens, manual: tokens !== listedTyped?.contextWindow };
  }

  return <section className="ai-add-models" aria-label="모델 추가">
    <div className="ai-settings-row ai-settings-title"><h3>{provider.name} 모델 추가</h3>
      <button type="button" onClick={onFetch}>목록 조회</button></div>
    <input className="ui-field" type="search" aria-label="모델 검색" placeholder="검색" value={adding.query}
      onChange={e => onChange({ ...adding, query: e.target.value })} />
    {adding.listed && <ul className="ai-model-list ai-model-choices" aria-label="조회된 모델">
      {visible.map(m => {
        const saved = registered.has(m.id);
        return <li key={m.id} className="ai-model-row" data-registered={saved || undefined}>
          <label className="ai-model-id" title={m.id}>
            <input type="checkbox" disabled={saved} checked={saved || adding.checked.has(m.id)} onChange={e => toggle(m.id, e.target.checked)} />
            {m.id}
          </label>
          <ModelBadges info={m.info} />
          <span className="ai-model-context">{shortTokens(m.contextWindow)}</span>
          {saved && <small>등록됨</small>}
        </li>;
      })}
      {visible.length === 0 && <li role="status">{adding.listed.length ? "결과 없음" : "모델 없음"}</li>}
    </ul>}
    <form className="ai-settings-row ai-add-direct" aria-label="ID로 추가" onSubmit={event => {
      event.preventDefault();
      const model = direct();
      if (model) onSave([model]);
    }}>
      <label>모델 ID<input className="ui-field" value={adding.id} aria-invalid={duplicate} onChange={e => typeId(e.target.value)} /></label>
      <label>컨텍스트 윈도우<input className="ui-field" value={adding.window} placeholder="자동" aria-invalid={invalidWindow}
        aria-describedby={invalidWindow ? windowErrorId : undefined}
        onChange={e => onChange({ ...adding, window: e.target.value, windowTouched: true })} /></label>
      <button type="submit" disabled={!direct()}>ID로 추가</button>
      {duplicate && <span>이미 등록된 모델 ID</span>}
      {invalidWindow && <span id={windowErrorId}>{WINDOW_RANGE}</span>}
    </form>
    <footer><button type="button" onClick={onCancel}>취소</button>
      <button type="button" disabled={!checked.length} onClick={() => onSave(checked.map(id => {
        const listed = adding.listed?.find(m => m.id === id);
        return { id, contextWindow: listed?.contextWindow ?? null, manual: false };
      }))}>{checked.length ? `선택 추가 (${checked.length})` : "선택 추가"}</button></footer>
  </section>;
}
