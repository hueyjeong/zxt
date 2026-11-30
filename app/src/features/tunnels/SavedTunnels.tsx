import { useEffect, useState, type FormEvent } from "react";
import { Pencil, Plus, Power, PowerOff, Trash2 } from "lucide-react";
import { DeleteDialog } from "../connections/DeleteDialog";
import type { SavedTarget } from "../connections/profiles";
import { IconButton } from "../ui/controls";
import { savedTunnelIpc, type SavedTunnel } from "./tunnelIpc";
import "./tunnel.css";

type Form = { id: string | null; targetId: string; host: string; remotePort: string; localPort: string; autoStart: boolean };

const STATE: Record<Exclude<SavedTunnel["state"], "failed">, string> = {
  stopped: "꺼짐", starting: "시작 중", ready: "수신 준비됨", approval: "승인 필요", missing: "대상 없음",
};

/** 저장 터널을 만들 수 있는 대상이다. 직접 SSH(Agent·키 파일·저장 비밀번호)와 SSM 대상만 고른다. */
function tunnelTarget(target: SavedTarget) {
  return target.defaultMethod === "ssm" || (target.defaultMethod === "ssh" && target.ssh.transport.kind === "direct" &&
    (target.ssh.auth.kind === "agent" || target.ssh.auth.kind === "keyFile" || target.ssh.auth.kind === "savedPassword"));
}

function port(value: string) {
  const number = Number(value);
  return /^\d+$/.test(value) && number >= 1 && number <= 65535 ? number : undefined;
}

const running = (tunnel: SavedTunnel) => tunnel.state === "starting" || tunnel.state === "ready";

export function SavedTunnels({ targets = [], ipc = savedTunnelIpc }: Readonly<{
  targets?: readonly SavedTarget[];
  ipc?: typeof savedTunnelIpc;
}>) {
  const [tunnels, setTunnels] = useState<readonly SavedTunnel[]>([]);
  const [error, setError] = useState("");
  const [form, setForm] = useState<Form>();
  const [formError, setFormError] = useState("");
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState<SavedTunnel>();
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let live = true;
    const load = () => ipc.list().then(list => {
      if (!live) return;
      setTunnels(list);
      setError("");
    }, failure => { if (live) setError(String(failure)); });
    void load();
    const timer = window.setInterval(() => void load(), 1000);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, [ipc, refresh]);

  const choices = targets.filter(tunnelTarget);
  const nameOf = (id: string) => targets.find(target => target.id === id)?.displayName ?? id;
  const label = (tunnel: SavedTunnel) => `${nameOf(tunnel.targetId)} · 127.0.0.1:${tunnel.localPort} → ${
    tunnel.host.includes(":") ? `[${tunnel.host}]` : tunnel.host}:${tunnel.remotePort}`;
  const remotePort = form && port(form.remotePort);
  const localPort = form && port(form.localPort);
  const valid = !!form && !!form.targetId && !!form.host.trim() && remotePort !== undefined && localPort !== undefined;

  async function act(work: () => Promise<unknown>) {
    setError("");
    try {
      await work();
    } catch (failure) {
      setError(String(failure));
    }
    setRefresh(value => value + 1);
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!form || !valid || saving) return;
    setSaving(true);
    setFormError("");
    try {
      const saved = await ipc.save({ id: form.id, targetId: form.targetId, host: form.host.trim(),
        remotePort: remotePort!, localPort: localPort!, autoStart: form.autoStart });
      if (saved) {
        setForm(undefined);
        setRefresh(value => value + 1);
      }
    } catch (failure) {
      setFormError(String(failure));
    }
    setSaving(false);
  }

  function edit(tunnel?: SavedTunnel) {
    setFormError("");
    setForm(tunnel
      ? { id: tunnel.id, targetId: tunnel.targetId, host: tunnel.host, remotePort: String(tunnel.remotePort),
        localPort: String(tunnel.localPort), autoStart: tunnel.autoStart }
      : { id: null, targetId: choices[0]?.id ?? "", host: "", remotePort: "", localPort: "", autoStart: false });
  }

  const change = (patch: Partial<Form>) => setForm(current => current && { ...current, ...patch });

  return <div className="workspace-side-body saved-tunnels">
    <div className="workspace-side-head">
      <h2>터널</h2>
      <IconButton icon={Plus} label="터널 추가" disabled={!!form} onClick={() => edit()} />
    </div>
    {error && <div className="connection-status" role="alert">{error}</div>}
    {form && <form className="saved-tunnel-form" aria-label={form.id ? "터널 수정" : "터널 추가"} onSubmit={event => void save(event)}>
      <label>접속 정보
        <select value={form.targetId} required onChange={event => change({ targetId: event.target.value })}>
          {!form.targetId && <option value="" />}
          {form.targetId && !choices.some(target => target.id === form.targetId) &&
            <option value={form.targetId}>{nameOf(form.targetId)}</option>}
          {choices.map(target => <option key={target.id} value={target.id}>{target.displayName}</option>)}
        </select>
      </label>
      <label>IP<input value={form.host} required spellCheck={false} autoComplete="off" onChange={event => change({ host: event.target.value })} /></label>
      <div className="saved-tunnel-ports">
        <label>원격 포트<input type="number" min={1} max={65535} required value={form.remotePort} onChange={event => change({ remotePort: event.target.value })} /></label>
        <label>로컬 포트<input type="number" min={1} max={65535} required value={form.localPort} onChange={event => change({ localPort: event.target.value })} /></label>
      </div>
      <label className="saved-tunnel-check"><input type="checkbox" checked={form.autoStart} onChange={event => change({ autoStart: event.target.checked })} />자동 시작</label>
      {formError && <div role="alert">{formError}</div>}
      <footer>
        <button type="submit" className="ui-button" disabled={!valid || saving}>저장</button>
        <button type="button" className="ui-button ghost" disabled={saving} onClick={() => setForm(undefined)}>취소</button>
      </footer>
    </form>}
    <ul className="saved-tunnel-list" aria-label="저장된 터널">
      {tunnels.map(tunnel => <li key={tunnel.id}>
        <div className="saved-tunnel-text">
          <span className="saved-tunnel-route" title={label(tunnel)}>{label(tunnel)}</span>
          <span className={`saved-tunnel-state ${tunnel.state}`} role="status">
            {tunnel.state === "failed" ? `실패: ${tunnel.error ?? ""}` : STATE[tunnel.state]}
          </span>
        </div>
        {running(tunnel)
          ? <IconButton icon={PowerOff} label="끄기" small onClick={() => void act(() => ipc.stop(tunnel.id))} />
          : <IconButton icon={Power} label="켜기" small onClick={() => void act(() => ipc.start(tunnel.id))} />}
        <IconButton icon={Pencil} label="수정" small disabled={running(tunnel) || !!form} onClick={() => edit(tunnel)} />
        <IconButton icon={Trash2} label="삭제" small danger onClick={() => setDeleting(tunnel)} />
      </li>)}
    </ul>
    {deleting && <DeleteDialog name={label(deleting)}
      onDelete={async () => {
        await ipc.delete(deleting.id);
        setRefresh(value => value + 1);
      }}
      onClose={() => setDeleting(undefined)} />}
  </div>;
}
