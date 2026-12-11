import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { SsoLoginButton, SsoLoginStatus, ssoExpired, useSsoLogin, type SsoLoginIpc } from "../ssm/ssoLogin";
import { tunnelIpc, type DesktopTunnelSource, type TunnelRequest, type TunnelStatus } from "./tunnelIpc";
import "./tunnel.css";

type CloseState = { kind: "closing" } | { kind: "unconfirmed"; error: string };
type Props = Readonly<{
  tab: string;
  targetId: string;
  method: "ssh" | "ssm";
  closeState?: CloseState;
  onShare(targetId: string, tab: string, id: string): Promise<void>;
  onOpenDesktop(protocol: "rdp" | "vnc", source: DesktopTunnelSource): void;
  ssoIpc?: SsoLoginIpc;
}>;

const states = {
  starting: "준비 중", ready: "수신 준비됨", failed: "시작 실패", disconnected: "끊김",
} satisfies Record<TunnelStatus["state"], string>;

/** 목적지 포트를 채우는 서비스 목록이다. */
export const SERVICES = {
  rdp: ["RDP", 3389], vnc: ["VNC", 5900], postgresql: ["PostgreSQL", 5432], mysql: ["MySQL", 3306],
  redis: ["Redis", 6379], http: ["HTTP", 80], https: ["HTTPS", 443],
} as const;

export function TunnelTab({ tab, targetId, method, closeState, onShare, onOpenDesktop, ssoIpc }: Props) {
  const windows = /Windows/.test(navigator.userAgent);
  const [direction, setDirection] = useState<Exclude<TunnelRequest["direction"], "ssm">>("local");
  const [tunnels, setTunnels] = useState<readonly TunnelStatus[]>([]);
  const [pending, setPending] = useState(false);
  const busy = useRef(false);
  const [error, setError] = useState("");
  const [statusError, setStatusError] = useState("");
  const closing = closeState !== undefined;
  // 이전 렌더의 run이 대기열을 실행할 때도 현재 닫힘 상태를 읽는다.
  const closingNow = useRef(closing);
  useLayoutEffect(() => { closingNow.current = closing; }, [closing]);
  // 이 탭에서 시작한 요청이다. AWS 로그인 뒤 같은 요청으로 다시 시작한다.
  const requests = useRef(new Map<string, TunnelRequest>());
  const retry = useRef<TunnelRequest | undefined>(undefined);
  // 다른 작업 중에 로그인이 끝나면 그 작업이 끝난 뒤 다시 시작한다.
  const queued = useRef<TunnelRequest | undefined>(undefined);
  const login = useSsoLogin(targetId, () => {
    const request = retry.current;
    retry.current = undefined;
    if (!request) return;
    if (busy.current) queued.current = request;
    else void run(() => begin(request));
  }, ssoIpc);
  const cancelLogin = login.cancel;
  // 닫히는 탭은 대기 중인 재시작을 버리고 진행 중인 로그인을 취소한다.
  useLayoutEffect(() => {
    if (!closing) return;
    queued.current = undefined;
    cancelLogin();
  }, [closing, cancelLogin]);

  useEffect(() => {
    if (closing) return;
    let stopped = false;
    let timer: number | undefined;
    async function observe() {
      // 조회 중에 시작한 요청은 이번 스냅샷에 없을 수 있으므로 조회 전에 알던 ID만 정리한다.
      const known = [...requests.current.keys()];
      try {
        const snapshot = await tunnelIpc.status(tab);
        if (stopped) return;
        const live = new Set(snapshot.map(tunnel => tunnel.id));
        for (const id of known) if (!live.has(id)) requests.current.delete(id);
        setTunnels(snapshot);
        setStatusError("");
      } catch (failure) {
        if (!stopped) setStatusError(String(failure));
      } finally {
        if (!stopped) timer = window.setTimeout(observe, 300);
      }
    }
    void observe();
    return () => { stopped = true; window.clearTimeout(timer); };
  }, [tab, closing]);

  async function run(action: () => Promise<unknown>) {
    if (closingNow.current || busy.current) return;
    busy.current = true;
    setPending(true);
    setError("");
    try { await action(); } catch (failure) { setError(String(failure)); }
    finally {
      busy.current = false;
      setPending(false);
      const next = queued.current;
      queued.current = undefined;
      if (next) void run(() => begin(next));
    }
  }

  async function begin(request: TunnelRequest) {
    const id = await tunnelIpc.start(tab, request);
    if (id !== null) requests.current.set(id, request);
  }

  function start(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (method === "ssh" && windows && direction === "remote") return;
    const fields = new FormData(event.currentTarget);
    const listen = Number(fields.get("listen"));
    const port = Number(fields.get("port"));
    const host = String(fields.get("host") ?? "").trim();
    const service = fields.get("protocol");
    const protocol = service === "rdp" || service === "vnc" ? service : undefined;
    const request: TunnelRequest = method === "ssm" ? { direction: "ssm", listen, port, host: host || undefined, protocol }
      : direction === "local" ? { direction, listen, host, port, protocol }
        : direction === "remote" ? { direction, listen, host, port }
          : { direction, listen };
    void run(() => begin(request));
  }

  // 서비스를 고르면 목적지 포트를 채운다. RDP·VNC는 원격 화면 열기의 프로토콜도 정한다.
  const service = <label>서비스 <select name="protocol" onChange={event => {
    const port = event.target.form?.elements.namedItem("port");
    const chosen = SERVICES[event.target.value as keyof typeof SERVICES];
    if (chosen && port instanceof HTMLInputElement) port.value = String(chosen[1]);
  }}>
    <option value="">TCP</option>
    {Object.entries(SERVICES).map(([value, [label]]) => <option key={value} value={value}>{label}</option>)}
  </select></label>;

  return <section className="tunnel-panel" aria-label="터널">
    <h2>터널</h2>
    {closeState?.kind === "closing" && <p role="status">종료 중</p>}
    {closeState?.kind === "unconfirmed" && <p role="alert">{closeState.error}</p>}
    {method === "ssm" ? <form onSubmit={start}>
      <fieldset disabled={closing || pending}>
        <label>수신 포트 <input name="listen" type="number" min="1" max="65535" /></label>
        <label>원격 호스트 <input name="host" defaultValue="" maxLength={253} /></label>
        <label>목적지 포트 <input name="port" type="number" min="1" max="65535" required /></label>
        {service}
        <button type="submit">시작</button>
      </fieldset>
    </form> : <>
      <form onSubmit={start}>
        <fieldset disabled={closing || pending}>
          <label>방향 <select value={direction} onChange={event => {
            const next = event.target.value;
            if (next === "local" || next === "dynamic" || (next === "remote" && !windows)) setDirection(next);
          }}>
            <option value="local">-L 로컬</option>
            <option value="remote" disabled={windows}>-R 원격</option>
            <option value="dynamic">-D SOCKS</option>
          </select></label>
          <label>수신 포트 <input name="listen" type="number" min="1" max="65535" required={direction === "remote"} /></label>
          {direction !== "dynamic" && <>
            <label>목적지 호스트 <input name="host" defaultValue="127.0.0.1" maxLength={253} required /></label>
            <label>목적지 포트 <input name="port" type="number" min="1" max="65535" required /></label>
          </>}
          {direction === "local" && service}
          <button type="submit">시작</button>
        </fieldset>
      </form>
      {windows && <p role="status">Windows에서 -R 원격 수신을 지원하지 않음</p>}
    </>}
    {!closing && error && <div role="alert">{error}</div>}
    {!closing && statusError && <div role="alert">상태 확인 실패: {statusError}</div>}
    {!closing && <SsoLoginStatus login={login} />}
    <ul aria-label="이 탭의 터널">
      {tunnels.map(tunnel => {
        const desktop = !closing && !statusError && tunnel.state === "ready" ? tunnel.desktop : undefined;
        return <li key={tunnel.id}>
          <strong>{tunnel.route}</strong> <span role="status">{tunnel.state === "starting" && tunnel.ssm ? "SSM 전달 준비 중" : states[tunnel.state]}</span>
          <div>{tunnel.endpoint} · 소유 탭: {tunnel.owners.join(", ")}</div>
          {tunnel.error && <div role="alert">{tunnel.error}</div>}
          {tunnel.state === "failed" && ssoExpired(tunnel.error) && requests.current.has(tunnel.id) &&
            <SsoLoginButton login={login} disabled={closing || pending}
              onStart={() => { retry.current = requests.current.get(tunnel.id); }} />}
          {(tunnel.state === "starting" || tunnel.state === "ready") &&
            <button type="button" disabled={closing || pending} onClick={() => void run(() => onShare(targetId, tab, tunnel.id))}>새 탭에 공유</button>}
          {(desktop?.protocol === "rdp" || desktop?.protocol === "vnc") &&
            <button type="button" onClick={() => onOpenDesktop(desktop.protocol, {
              tabHandle: tab, tunnelId: tunnel.id, targetId: desktop.targetId, destination: desktop.destination,
            })}>{desktop.protocol === "rdp" ? "RDP로 열기" : "VNC로 열기"}</button>}
        </li>;
      })}
    </ul>
  </section>;
}
