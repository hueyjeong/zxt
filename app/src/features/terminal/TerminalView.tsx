import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { invoke } from "@tauri-apps/api/core";
import { RotateCcw, Vault } from "lucide-react";
import { registerScreen, terminalLines } from "../ai/screen";
import { rightClick, type TerminalClipboard } from "./rightClick";
import { useEffect, useImperativeHandle, useLayoutEffect, useRef, useState, type Ref } from "react";
import type { ElevationRequest } from "../elevation/elevation";
import { SsoLoginAction, ssoExpired, useSsoLogin, type SsoLoginIpc } from "../ssm/ssoLogin";
import { IconButton } from "../ui/controls";
import { connectLocalTerminal, tauriIpc, type LocalTerminal, type LocalTerminalIpc, type TerminalStatus } from "./session";
import { watchAiRun } from "./aiRun";
import { useTerminalAppearance, type TerminalAppearance } from "./appearance";
import { section, useSettings } from "../settings/settings";
import "./terminal.css";

export interface TerminalViewProps {
  readonly active: boolean;
  readonly focusRequested: boolean;
  /** 같은 탭의 포커스를 다시 요청할 때마다 바뀐다. */
  readonly focusSeq?: number;
  readonly clipboard?: TerminalClipboard;
  readonly label: string;
  readonly targetId?: string;
  readonly ipc?: LocalTerminalIpc;
  readonly remote?: boolean;
  readonly ssh?: boolean;
  readonly remoteEditor?: true;
  readonly elevation?: ElevationRequest;
  readonly closing?: boolean;
  readonly closeRef?: Ref<{ confirmClose(): Promise<void> }>;
  readonly onStatus?: (status: TerminalStatus, sessionId?: string) => void;
  /** 열기에 실패하면 다시 연결 단추를 보인다. */
  readonly reconnect?: boolean;
  readonly ssoIpc?: SsoLoginIpc;
  /** 저장 비밀번호 인증 실패 뒤 금고에서 다시 가져온다. 저장하면 true다. */
  readonly vaultReimport?: (targetId: string) => Promise<boolean>;
}

const reimportFromVault = (targetId: string) => invoke<boolean>("vault_reimport", { targetId });
/** 금고에서 다시 가져와 저장한 대상 ID를 같은 창의 다른 탭에 알리는 이벤트다. */
const VAULT_REIMPORTED = "zxt-vault-reimported";
/** Rust `vault_ipc.rs`의 잠금 해제 창 취소 문구다. */
const UNLOCK_CANCELLED = "잠금 해제 취소됨";

function text(status: TerminalStatus) {
  switch (status.kind) {
    case "opening": return "여는 중";
    case "connecting": return "연결 중";
    case "running": return status.notice ?? null;
    case "exited": return `종료 코드 ${status.value}`;
    case "disconnected": return `단절: ${status.value}`;
    case "failed": return `열기 실패: ${status.value}`;
  }
}

export function TerminalView({ active, focusRequested, focusSeq, clipboard, label, targetId, ipc, remote, ssh, remoteEditor, elevation, closing, closeRef, onStatus, reconnect, ssoIpc, vaultReimport = reimportFromVault }: TerminalViewProps) {
  const host = useRef<HTMLDivElement>(null);
  const session = useRef<LocalTerminal | undefined>(undefined);
  const clipboardRef = useRef(clipboard);
  clipboardRef.current = clipboard;
  const stopRequested = useRef(false);
  useImperativeHandle(closeRef, () => ({
    async confirmClose() {
      stopRequested.current = true;
      await session.current?.confirmClose();
    },
  }), []);
  const refresh = useRef<((visible: boolean, ready: boolean, requested: boolean) => void) | null>(null);
  const appearance = useTerminalAppearance(targetId);
  const appearanceRef = useRef(appearance);
  appearanceRef.current = appearance;
  const applyAppearance = useRef<((next: TerminalAppearance) => void) | null>(null);
  const [status, setStatus] = useState<TerminalStatus>({ kind: "opening" });
  const [aiRunning, setAiRunning] = useState(false);
  const [vault, setVault] = useState<Readonly<{ busy?: true; status?: string; error?: string }>>({});
  const settings = useSettings();
  const statusListener = useRef(onStatus);
  useLayoutEffect(() => { statusListener.current = onStatus; }, [onStatus]);
  // 세대를 올리면 기존 세션을 닫고 같은 대상으로 새 세션을 연다.
  const [generation, setGeneration] = useState(0);
  function reopen() {
    const opening: TerminalStatus = { kind: "opening" };
    setStatus(opening);
    statusListener.current?.(opening);
    setGeneration(value => value + 1);
  }
  const closingNow = useRef(closing);
  useLayoutEffect(() => { closingNow.current = closing; }, [closing]);
  // 닫히는 탭은 로그인에 성공해도 다시 열지 않는다.
  const ssoLogin = useSsoLogin(targetId, () => { if (!closingNow.current) reopen(); }, ssoIpc);
  const cancelSsoLogin = ssoLogin.cancel;
  useLayoutEffect(() => { if (closing) cancelSsoLogin(); }, [closing, cancelSsoLogin]);

  useLayoutEffect(() => {
    const element = host.current;
    if (!element) return;
    const term = new Terminal({
      allowProposedApi: false,
      ...appearanceRef.current,
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(element);
    const unregister = registerScreen(element, () => terminalLines(term));
    let acceptsUserInput = false;
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown" || event.key !== "Enter" || !event.shiftKey ||
        event.ctrlKey || event.altKey || event.metaKey || event.keyCode === 229) return true;
      if (event.isComposing) return false;
      event.preventDefault();
      if (acceptsUserInput && !stopRequested.current) term.input("\x1b[13;2u", true);
      return false;
    });
    const inputEvents = ["keydown", "keypress", "keyup", "beforeinput", "input", "paste", "compositionstart", "compositionupdate",
      "compositionend", "drop", "mousedown", "mouseup", "mousemove", "wheel", "auxclick", "contextmenu"];
    function blockUserInput(event: Event) {
      if (acceptsUserInput) return;
      event.preventDefault();
      event.stopImmediatePropagation();
    }
    // xterm의 onData에는 입력 출처가 없다. 준비 전 DOM 입력만 차단하고 파서 응답은 전달한다.
    if (remote) for (const type of inputEvents) element.addEventListener(type, blockUserInput, { capture: true, passive: false });
    let disposed = false;
    // 포커스가 없던 창을 고르려는 우클릭은 붙여넣지 않는다. 작업 공간이 mousedown에서 포커스를 옮기므로
    // 그보다 먼저 실행되는 window 캡처에서 누르기 전 상태를 기록한다.
    let focusedBeforePress = false;
    const hasFocus = () => element.contains(element.ownerDocument.activeElement);
    const onPress = (event: MouseEvent) => {
      if (event.button === 2 && event.target instanceof Node && element.contains(event.target)) focusedBeforePress = hasFocus();
    };
    window.addEventListener("mousedown", onPress, { capture: true });
    // 웹뷰 기본 메뉴 대신 복사·붙여넣기를 한다. 캡처 단계에서 멈춰 xterm의 우클릭 선택 처리도 막는다.
    // Shift 우클릭은 앱 전역처럼 기본 메뉴를 남긴다.
    const onContextMenu = (event: MouseEvent) => {
      const allowPaste = focusedBeforePress;
      focusedBeforePress = false;
      if (event.shiftKey) return;
      event.preventDefault();
      event.stopPropagation();
      rightClick(term, clipboardRef.current ?? navigator.clipboard,
        () => allowPaste && !disposed && acceptsUserInput && !stopRequested.current && hasFocus());
    };
    element.addEventListener("contextmenu", onContextMenu, { capture: true });
    const subscription = term.onData((data) => session.current?.input(data, "terminal"));
    // AI 명령은 Rust가 이 탭의 세션 ID로 입력한다. 여기서는 입력 지점 표지를 걸고 종료 표지를 보고한다.
    const terminalIpc = ipc ?? tauriIpc;
    let sessionId: string | undefined;
    let aiRun: { readonly nonce: string; dispose(): void } | undefined;
    const endAiRun = () => {
      aiRun?.dispose();
      aiRun = undefined;
      setAiRunning(false);
    };
    const stopAiRuns = terminalIpc.aiRuns?.((event) => {
      if (disposed || event.id !== sessionId) return;
      if (!event.active) {
        // 감시는 남겨 시간 초과 뒤 늦게 온 종료 표지도 보고한다. Rust는 그 보고로 미종료 상태를 푼다.
        if (aiRun?.nonce === event.nonce) setAiRunning(false);
        return;
      }
      endAiRun();
      setAiRunning(true);
      const watch = watchAiRun(term, event, (report) => {
        void terminalIpc.aiReport?.(event.id, event.nonce, report).catch(() => {});
      });
      aiRun = { nonce: event.nonce, dispose: () => watch.dispose() };
    });
    const layout = () => {
      if (!element.clientWidth || !element.clientHeight) return;
      fit.fit();
      const dimensions = { cols: term.cols, rows: term.rows };
      if (!session.current) {
        if (stopRequested.current) return;
        session.current = connectLocalTerminal(dimensions, (bytes, parsed) => term.write(bytes, parsed), (next, id) => {
          if (id !== undefined) sessionId = id;
          setStatus(next);
          statusListener.current?.(next, id);
        }, ipc, targetId, remote, !!(remote || ssh), remoteEditor, elevation);
      } else {
        session.current.resize(dimensions);
      }
    };
    const observer = new ResizeObserver(layout);
    observer.observe(element);
    refresh.current = (visible, ready, requested) => {
      acceptsUserInput = visible && ready;
      if (visible) layout();
      if (!visible || !ready) term.blur();
      else if (requested) term.focus();
    };
    let applied = appearanceRef.current;
    // 설정이 바뀌면 열린 세션을 유지한 채 글꼴을 바꾸고 행·열을 다시 맞춘다.
    applyAppearance.current = (next) => {
      if (next === applied) return;
      applied = next;
      Object.assign(term.options, next);
      layout();
    };
    return () => {
      unregister();
      refresh.current = null;
      applyAppearance.current = null;
      observer.disconnect();
      subscription.dispose();
      stopAiRuns?.();
      endAiRun();
      if (remote) for (const type of inputEvents) element.removeEventListener(type, blockUserInput, true);
      disposed = true;
      window.removeEventListener("mousedown", onPress, true);
      element.removeEventListener("contextmenu", onContextMenu, true);
      session.current?.close();
      session.current = undefined;
      term.dispose();
    };
  }, [targetId, ipc, remote, ssh, remoteEditor, elevation, generation]);

  useLayoutEffect(() => { applyAppearance.current?.(appearance); }, [appearance]);

  useLayoutEffect(() => {
    refresh.current?.(active, !closing && status.kind === "running", focusRequested);
  }, [active, closing, status.kind, focusRequested, focusSeq]);

  const message = text(status);
  const failed = status.kind === "failed" && !closing;
  const expired = failed && !!targetId && !elevation && ssoExpired(status.value);
  const vaultItem = targetId === undefined ? undefined : section(section(settings, "profiles"), targetId).vaultItem;
  const rejected = status.kind === "disconnected" && status.code === "authRejected" && typeof vaultItem === "string" && !closing;
  const reimport = () => {
    if (!targetId || vault.busy) return;
    setVault({ busy: true, status: "가져오는 중" });
    vaultReimport(targetId).then(saved => {
      setVault(saved ? {} : { status: "가져오기 취소됨" });
      // 같은 대상에서 인증에 실패한 탭은 모두 다시 접속한다.
      if (saved) window.dispatchEvent(new CustomEvent(VAULT_REIMPORTED, { detail: targetId }));
    }, (error: unknown) => {
      const text = String(error);
      setVault(text === UNLOCK_CANCELLED ? { status: text } : { error: text });
    });
  };
  useEffect(() => {
    if (!rejected) return;
    const onReimported = (event: Event) => {
      if ((event as CustomEvent<string>).detail === targetId && !closingNow.current) reopen();
    };
    window.addEventListener(VAULT_REIMPORTED, onReimported);
    return () => window.removeEventListener(VAULT_REIMPORTED, onReimported);
  });
  return (
    <section className="terminal-view" aria-label={label} hidden={!active}>
      <div className="terminal-screen" ref={host} data-screen-source="" inert={closing || status.kind !== "running"} />
      {(message || aiRunning || expired || (failed && reconnect)) && <div className="terminal-status">
        {message && <span role="status">{message}</span>}
        {rejected && <IconButton icon={Vault} label="금고에서 다시 가져오기" small disabled={vault.busy} onClick={reimport} />}
        {rejected && vault.status && <span role="status">{vault.status}</span>}
        {rejected && vault.error && <span role="alert">{vault.error}</span>}
        {aiRunning && <span role="status">AI 실행 중</span>}
        {expired ? <SsoLoginAction login={ssoLogin} />
          : failed && reconnect && <IconButton icon={RotateCcw} label="다시 연결" small onClick={reopen} />}
      </div>}
    </section>
  );
}
