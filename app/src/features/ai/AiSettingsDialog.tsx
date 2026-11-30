import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { parseWindow } from "./contextTokens";
import { providerKinds, settingsIpc, type Model, type ProviderDraft, type Settings } from "./settingsIpc";

export function AiSettingsDialog({ onClose }: { onClose(): void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [settings, setSettings] = useState<Settings>();
  const [id, setId] = useState("");
  const [draft, setDraft] = useState<ProviderDraft>();
  const [model, setModel] = useState<{ id: string; window: string; existing: boolean }>();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const provider = settings?.providers.find(p => p.id === id);
  const windowErrorId = useId();
  const modelErrorId = useId();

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

  async function change(request: () => Promise<Settings>, saved?: (data: Settings) => void) {
    setBusy(true);
    setError("");
    try {
      const data = await request();
      setSettings(data);
      saved?.(data);
    } catch (reason) { setError(String(reason)); }
    finally { setBusy(false); }
  }
  function editModel(saved?: Model) {
    setError("");
    setModel({ id: saved?.id ?? "", window: saved ? String(saved.contextWindow) : "", existing: !!saved });
  }
  const tokens = model && parseWindow(model.window);
  const invalidWindow = !!model?.window && !tokens;
  const duplicate = model && !model.existing && provider?.models.some(m => m.id === model.id.trim());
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
    {settings && <fieldset disabled={busy}>
      {draft ? <form onSubmit={event => {
        event.preventDefault();
        void change(() => settingsIpc.saveProvider({ id: draft.id, name: draft.name.trim(), kind: draft.kind,
          ...(draft.kind === "compatible" && { baseUrl: draft.baseUrl?.trim() }) }), data => {
          setId(draft.id ?? data.providers.find(p => !settings.providers.some(old => old.id === p.id))?.id ?? "");
          setDraft(undefined);
        });
      }}>
        <label>이름<input required value={draft.name} onChange={e => setDraft({ ...draft, name: e.target.value })} /></label>
        <label>종류<select value={draft.kind} onChange={e => setDraft({ ...draft, kind: e.target.value as ProviderDraft["kind"], baseUrl: "" })}>
          {Object.entries(providerKinds).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
        </select></label>
        {draft.kind === "compatible" && <label>기본 URL<input required type="url" value={draft.baseUrl ?? ""} onChange={e => setDraft({ ...draft, baseUrl: e.target.value })} /></label>}
        <footer><button type="button" onClick={() => { setDraft(undefined); setError(""); }}>취소</button><button type="submit" disabled={!draft.name.trim()}>프로바이더 저장</button></footer>
      </form> : model && provider ? <form onSubmit={event => {
        event.preventDefault();
        if (tokens && model.id.trim() && !duplicate) void change(() => settingsIpc.saveModel(provider.id, model.id.trim(), tokens), () => setModel(undefined));
      }}>
        <label>모델 ID<input required readOnly={model.existing} value={model.id} aria-invalid={!!duplicate} aria-describedby={duplicate ? modelErrorId : undefined} onChange={e => setModel({ ...model, id: e.target.value })} /></label>
        {duplicate && <span id={modelErrorId}>이미 등록된 모델 ID</span>}
        <label>컨텍스트 윈도우<input required value={model.window} aria-invalid={invalidWindow} aria-describedby={invalidWindow ? windowErrorId : undefined} onChange={e => setModel({ ...model, window: e.target.value })} /></label>
        {invalidWindow && <span id={windowErrorId}>1~100,000,000 토큰 (정수, K, M)</span>}
        <footer><button type="button" onClick={() => { setModel(undefined); setError(""); }}>취소</button><button type="submit" disabled={!model.id.trim() || !tokens || !!duplicate}>모델 저장</button></footer>
      </form> : confirmDelete && provider ? <section>
        <p>{provider.name} 삭제</p><footer><button type="button" onClick={() => { setConfirmDelete(false); setError(""); }}>취소</button>
        <button type="button" onClick={() => void change(() => settingsIpc.deleteProvider(id), data => {
          setId(data.providers[0]?.id ?? ""); setConfirmDelete(false);
        })}>삭제 확인</button></footer>
      </section> : <>
        <div className="ai-settings-row"><label>프로바이더<select disabled={!settings.providers.length} value={id} onChange={e => { setId(e.target.value); setError(""); }}>
          {settings.providers.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select></label><button type="button" onClick={() => { setDraft({ name: "", kind: "openai" }); setError(""); }}>프로바이더 추가</button></div>
        {provider && <>
          <div className="ai-settings-row"><span>{providerKinds[provider.kind]} · {provider.baseUrl}</span>
            <button type="button" onClick={() => { setDraft({ id, name: provider.name, kind: provider.kind, baseUrl: provider.baseUrl }); setError(""); }}>편집</button>
            <button type="button" onClick={() => { setConfirmDelete(true); setError(""); }}>삭제</button></div>
          {provider.kind !== "ollama" && <div className="ai-settings-row"><span>API 키: {provider.keySaved === null ? "확인 불가" : provider.keySaved ? "저장됨" : "없음"}</span>
            <button type="button" onClick={() => void change(() => settingsIpc.setKey(id, false))}>키 입력</button>
            {provider.keySaved && <button type="button" onClick={() => void change(() => settingsIpc.setKey(id, true))}>키 삭제</button>}</div>}
          <div className="ai-settings-row"><h3>모델</h3><button type="button" onClick={() => void change(() => settingsIpc.models(id))}>목록 조회</button>
            <button type="button" onClick={() => editModel()}>모델 추가</button></div>
          {provider.models.map(m => <div className="ai-settings-row" key={m.id}><span>{m.id}</span><span>{m.contextWindow}</span>
            <button type="button" aria-label={`${m.id} 편집`} onClick={() => editModel(m)}>편집</button></div>)}
        </>}
      </>}
    </fieldset>}
  </dialog>;
}
