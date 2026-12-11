import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AiRunEvent, AiRunReport } from "./aiRun";
import type { ConnectionTestRun } from "../connections/profiles";
import type { ElevationRequest } from "../elevation/elevation";

export type TerminalStatus =
  | { kind: "opening" | "connecting" | "running"; notice?: string }
  | { kind: "exited"; value: number }
  | { kind: "disconnected" | "failed"; value: string; code?: "authRejected" };

type End = Extract<TerminalStatus, { kind: "exited" }> | { kind: "disconnected"; value: string; code?: "authRejected" };
export type Dimensions = { rows: number; cols: number };
type Message = ArrayBuffer | End | { kind: "connecting" | "ready" | "auth_rejected" } | { kind: "notice"; value: string };
/** Rust `terminal::AUTH_REJECTED`와 같은 문구다. */
export const AUTH_REJECTED = "저장 비밀번호 인증 실패";

export interface LocalTerminalIpc {
  open(size: Dimensions, receive: (message: Message) => void, targetId?: string, remoteEditor?: true, elevation?: ElevationRequest): Promise<string>;
  start(id: string): Promise<void>;
  input(id: string, bytes: Uint8Array): Promise<void>;
  resize(id: string, size: Dimensions): Promise<void>;
  ack(id: string, position: number): Promise<void>;
  close(id: string): Promise<unknown>;
  /** Rust가 AI 명령 실행을 시작·종료할 때 알린다. 구독 해제 함수를 돌려준다. */
  aiRuns?(listener: (event: AiRunEvent) => void): () => void;
  aiReport?(id: string, nonce: string, report: AiRunReport): Promise<void>;
}

export const tauriIpc: LocalTerminalIpc = {
  open: (size, receive, targetId, remoteEditor, elevation) => elevation === undefined
    ? invoke("terminal_open", {
      ...size, output: new Channel(receive), ...(targetId === undefined ? {} : { targetId }),
      ...(remoteEditor === true ? { remoteEditor } : {}),
    })
    : elevation.targetId === undefined
      ? invoke("elevation_open", {
        ...size, output: new Channel(receive), program: elevation.program, args: [...elevation.args], item: elevation.item,
      })
      : invoke("elevation_open_remote", {
        ...size, output: new Channel(receive), targetId: elevation.targetId,
        program: elevation.program, args: [...elevation.args], item: elevation.item,
      }),
  start: (id) => invoke("terminal_start", { id }),
  input: (id, bytes) => invoke("terminal_input", { id, bytes: Array.from(bytes) }),
  resize: (id, size) => invoke("terminal_resize", { id, ...size }),
  ack: (id, position) => invoke("terminal_ack", { id, position }),
  close: (id) => invoke("terminal_close", { id }),
  aiRuns: (listener) => {
    const stop = listen<AiRunEvent>("terminal-ai-run", (event) => listener(event.payload));
    return () => { void stop.then((unlisten) => unlisten(), () => {}); };
  },
  aiReport: (id, nonce, report) => invoke("terminal_ai_report", { id, nonce, report }),
};

export function sshTestIpc(run: ConnectionTestRun, cancel: () => Promise<void>): LocalTerminalIpc {
  return {
    ...tauriIpc,
    open: (size, receive) => invoke("connection_ssh_test_attach", { run, ...size, output: new Channel(receive) }),
    close: cancel,
  };
}

export interface LocalTerminal {
  input(data: string, source?: "user" | "terminal"): void;
  resize(size: Dimensions): void;
  close(): void;
  confirmClose(): Promise<void>;
}

export function connectLocalTerminal(
  initialSize: Dimensions,
  write: (bytes: Uint8Array, parsed: () => void) => void,
  status: (status: TerminalStatus, sessionId?: string) => void,
  ipc = tauriIpc,
  targetId?: string,
  remote = false,
  confirmExit = remote,
  remoteEditor?: true,
  elevation?: ElevationRequest,
): LocalTerminal {
  let id: string | undefined;
  let stopped = false;
  let started = false;
  let receiving = false;
  let ready = false;
  let notice: string | undefined;
  let closing: Promise<void> | undefined;
  // Rust limits unacknowledged output, including bytes received before the start reply.
  const earlyOutput: Message[] = [];
  let latestSize = initialSize;
  let position = 0;
  let inputs = Promise.resolve();
  let resizes = Promise.resolve();
  const encoder = new TextEncoder();

  const release = () => {
    if (id === undefined) return;
    const handle = id;
    id = undefined;
    // A concurrent native exit may already have removed this ID.
    void ipc.close(handle).catch(console.error);
  };
  const failOperation = (error: unknown) => {
    // Native exit can reject input/resize before its ordered final status arrives.
    if (error !== "세션이 닫혔습니다") fail(error);
  };
  const fail = (error: unknown) => {
    if (stopped) return;
    const sessionId = id;
    stopped = true;
    earlyOutput.length = 0;
    if (!confirmExit) release();
    status({ kind: started ? "disconnected" : "failed", value: String(error) }, sessionId);
  };
  const receive = (message: Message) => {
    if (stopped) return;
    if (id === undefined) {
      // terminal_open 해소 전 도착한 폴백 안내도 잃지 않는다.
      if (!(message instanceof ArrayBuffer) && message.kind === "notice") earlyOutput.push(message);
      return;
    }
    if (!remote && !ready && !(message instanceof ArrayBuffer) && message.kind === "connecting") {
      // SSH-over-SSM 탭은 시작 응답 전에 전달 준비 단계를 받는다.
      status({ kind: "connecting", notice }, id);
      return;
    }
    if (!receiving) {
      earlyOutput.push(message);
      return;
    }
    if (message instanceof ArrayBuffer) {
      const handle = id;
      try {
        write(new Uint8Array(message), () => {
          if (stopped) return;
          position += message.byteLength;
          void ipc.ack(handle, position).catch(failOperation);
        });
      } catch (error) {
        fail(error);
      }
      return;
    }
    if (message.kind === "notice") {
      notice = message.value;
      status({ kind: ready ? "running" : "opening", notice }, id);
      return;
    }
    if (message.kind === "connecting" || message.kind === "ready") {
      if (!remote || ready) return;
      ready = message.kind === "ready";
      status({ kind: ready ? "running" : "connecting", notice }, id);
      return;
    }
    // 저장 비밀번호 인증 실패는 구조화된 코드가 붙은 단절로 보인다.
    const end: End | undefined = message.kind === "auth_rejected" ? { kind: "disconnected", value: AUTH_REJECTED, code: "authRejected" }
      : message.kind === "exited" || message.kind === "disconnected" ? message : undefined;
    if (!end) return;
    const sessionId = id;
    stopped = true;
    if (!confirmExit) id = undefined;
    status(end, sessionId);
  };

  const flushSize = (size: Dimensions) => {
    resizes = resizes.then(async () => {
      if (!stopped && size === latestSize && id !== undefined) await ipc.resize(id, size);
    }).catch((error: unknown) => {
      if (size === latestSize) failOperation(error);
    });
  };

  status({ kind: "opening" });
  // React StrictMode에서 첫 마운트가 해제되면 네이티브 세션을 열지 않는다.
  const opened = Promise.resolve().then(async () => {
    if (stopped) return;
    id = await ipc.open(initialSize, receive, targetId, remoteEditor, elevation);
    return id;
  });
  void (async () => {
    const sessionId = await opened;
    if (sessionId === undefined) return;
    if (stopped) {
      if (remote) status({ kind: "opening" }, sessionId);
      if (!confirmExit) release();
      return;
    }
    status({ kind: "opening" }, sessionId);
    const starting = ipc.start(sessionId);
    if (remote) {
      receiving = true;
      for (const message of earlyOutput) receive(message);
      earlyOutput.length = 0;
    }
    await starting;
    if (stopped) return;
    started = true;
    if (!remote) {
      receiving = ready = true;
      for (const message of earlyOutput) receive(message);
      earlyOutput.length = 0;
      if (stopped) return;
      status({ kind: "running", notice }, sessionId);
    }
    if (latestSize !== initialSize) flushSize(latestSize);
  })().catch(fail);

  return {
    input(data: string, source = "user") {
      if (stopped || id === undefined || !(source === "terminal" ? receiving : ready)) return;
      inputs = inputs.then(async () => {
        if (!stopped && id !== undefined) await ipc.input(id, encoder.encode(data));
      }).catch(failOperation);
    },
    resize(size: Dimensions) {
      if (size.rows === latestSize.rows && size.cols === latestSize.cols) return;
      latestSize = size;
      if (started) flushSize(size);
    },
    close() {
      stopped = true;
      earlyOutput.length = 0;
      if (confirmExit) void this.confirmClose().catch(console.error);
      else release();
    },
    confirmClose() {
      stopped = true;
      earlyOutput.length = 0;
      closing ??= opened.then(async (sessionId) => {
        if (sessionId === undefined || id === undefined) return;
        if (await ipc.close(sessionId) !== null) throw new Error("종료 확인 불가");
        id = undefined;
      }, () => { /* 열린 앱 세션 ID가 없으면 시작을 호출하지 않았다. */ })
        .finally(() => { closing = undefined; });
      return closing;
    },
  };
}
