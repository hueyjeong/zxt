import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";

// 명령과 항목은 `.omc/handoffs/contract-transfer.md`(Rust `transfer/`)의 계약이다.
const PLAIN = [["connections", "연결·그룹"], ["tunnels", "터널"], ["ai", "AI 프로바이더·모델"], ["settings", "설정·테마"], ["agent", "지침·스킬"]] as const;
const ENCRYPTED = [["mcp", "MCP 설정"], ["conversations", "대화"], ["secrets", "저장된 비밀번호·API 키"]] as const;
type Item = (typeof PLAIN)[number][0] | (typeof ENCRYPTED)[number][0];
const NAMES: Record<string, string> = Object.fromEntries([...PLAIN, ...ENCRYPTED]);

type Exported = { file: string; files: number; secrets: number; skipped: string[] };
type Preview = { id: number; items: { item: Item; added: number; conflicts: number }[]; allowRules: string[]; referenced: string[] };

export function TransferPanel({ setBusy: lock }: { setBusy(busy: boolean): void }) {
  const [items, setItems] = useState<ReadonlySet<Item>>(new Set(PLAIN.map(([item]) => item)));
  const [encrypt, setEncrypt] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [exported, setExported] = useState<Exported>();
  const [preview, setPreview] = useState<Preview>();
  const [overwrite, setOverwrite] = useState(false);
  const [backup, setBackup] = useState("");
  // 탭을 바꾸거나 창을 닫으면 남은 미리 보기를 버린다.
  const pending = useRef<number | undefined>(undefined);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      if (pending.current !== undefined) void invoke("transfer_cancel", { id: pending.current }).catch(() => {});
      lock(false);
    };
  }, [lock]);

  async function run(job: () => Promise<void>) {
    setBusy(true);
    lock(true);
    setError("");
    try { await job(); } catch (reason) { setError(String(reason)); } finally { setBusy(false); lock(false); }
  }
  const toggle = (item: Item, on: boolean) => setItems(current => {
    const next = new Set(current);
    if (on) next.add(item); else next.delete(item);
    return next;
  });
  const showPreview = (next?: Preview) => { pending.current = next?.id; setPreview(next); };

  const exportFile = () => run(async () => {
    const order = [...PLAIN, ...ENCRYPTED].map(([item]) => item).filter(item => items.has(item));
    // 실패하면 앞선 내보내기 결과를 지운다.
    const result = await invoke<Exported | null>("transfer_export", { items: order, encrypt }).catch(reason => { setExported(undefined); throw reason; });
    if (result) setExported(result);
  });
  const importFile = () => run(async () => {
    const result = await invoke<Preview | null>("transfer_preview");
    if (!result) return;
    // 기다리는 사이 패널이 사라졌으면 받은 미리 보기를 바로 버린다.
    if (!alive.current) { await invoke("transfer_cancel", { id: result.id }); return; }
    setBackup("");
    setOverwrite(false);
    showPreview(result);
  });
  // 미리 보기 ID는 한 번만 쓸 수 있으므로 적용이 실패해도 미리 보기를 닫는다.
  const apply = (id: number) => run(async () => {
    pending.current = undefined;
    const result = await invoke<{ backup: string }>("transfer_apply", { id, overwrite }).finally(() => setPreview(undefined));
    setBackup(result.backup);
    // 창 포커스의 다시 읽기 경로(설정·테마, 연결 트리와 그에 묶인 AI 설정)를 그대로 쓴다. 터널 목록은 스스로 주기적으로 읽는다.
    window.dispatchEvent(new Event("focus"));
  });
  const cancel = (id: number) => {
    showPreview(undefined);
    void invoke("transfer_cancel", { id }).catch(reason => setError(String(reason)));
  };

  const check = (item: Item, label: string, disabled = false) => <label key={item}>
    <input type="checkbox" checked={items.has(item)} disabled={busy || disabled} onChange={e => toggle(item, e.target.checked)} />{label}
  </label>;

  return <>
    {error && <p role="alert">{error}</p>}
    {busy && <p role="status">진행 중</p>}
    <section aria-label="내보내기">
      <h3>내보내기</h3>
      <div className="settings-checks">
        {PLAIN.map(([item, label]) => check(item, label))}
        <label><input type="checkbox" checked={encrypt} disabled={busy} onChange={e => {
          setEncrypt(e.target.checked);
          if (!e.target.checked) setItems(current => new Set([...current].filter(item => !ENCRYPTED.some(([secret]) => secret === item))));
        }} />비밀번호로 암호화</label>
        {ENCRYPTED.map(([item, label]) => check(item, label, !encrypt))}
      </div>
      <button type="button" disabled={busy || items.size === 0} onClick={() => void exportFile()}>내보내기</button>
      {exported && <dl className="settings-result">
        <dt>파일</dt><dd>{exported.file}</dd>
        <dt>파일 수</dt><dd>{exported.files}</dd>
        <dt>비밀 수</dt><dd>{exported.secrets}</dd>
      </dl>}
      {!!exported?.skipped.length && <>
        <h4>넣지 못한 파일</h4>
        <ul>{exported.skipped.map(path => <li key={path}><code>{path}</code></li>)}</ul>
      </>}
    </section>
    <section aria-label="가져오기">
      <h3>가져오기</h3>
      {!preview && <button type="button" disabled={busy} onClick={() => void importFile()}>가져오기</button>}
      {preview && <>
        <table className="settings-table">
          <thead><tr><th>항목</th><th>추가</th><th>충돌</th></tr></thead>
          <tbody>{preview.items.map(({ item, added, conflicts }) =>
            <tr key={item}><td>{NAMES[item] ?? item}</td><td>{added}</td><td>{conflicts}</td></tr>)}</tbody>
        </table>
        {preview.allowRules.length > 0 && <>
          <h4>허용 규칙 {preview.allowRules.length}개</h4>
          <ul>{preview.allowRules.map(rule => <li key={rule}><code>{rule}</code></li>)}</ul>
        </>}
        {preview.referenced.length > 0 && <>
          <h4>경로가 끊기는 연결</h4>
          <ul>{preview.referenced.map(name => <li key={name}>{name}</li>)}</ul>
        </>}
        <fieldset className="settings-checks" disabled={busy}>
          <legend>충돌</legend>
          <label><input type="radio" name="transfer-conflict" checked={!overwrite} onChange={() => setOverwrite(false)} />건너뛰기</label>
          <label><input type="radio" name="transfer-conflict" checked={overwrite} onChange={() => setOverwrite(true)} />덮어쓰기</label>
        </fieldset>
        <button type="button" disabled={busy} onClick={() => void apply(preview.id)}>적용</button>
        <button type="button" disabled={busy} onClick={() => cancel(preview.id)}>취소</button>
      </>}
      {backup && <dl className="settings-result"><dt>백업</dt><dd>{backup}</dd></dl>}
    </section>
  </>;
}
