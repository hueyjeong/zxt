// @vitest-environment jsdom
import { Terminal } from "@xterm/xterm";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { watchAiRun, type AiRunEvent, type AiRunReport } from "./aiRun";
import { TerminalView } from "./TerminalView";
import type { LocalTerminalIpc } from "./session";

vi.hoisted(() => {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
});

const start = (shell: AiRunEvent["shell"] = "posix", nonce = "n1"): AiRunEvent => ({ id: "s1", nonce, shell, active: true });

function fixture() {
  const term = new Terminal({ cols: 60, rows: 12, allowProposedApi: false });
  const reports: AiRunReport[] = [];
  const write = (data: string) => new Promise<void>((resolve) => term.write(data, resolve));
  return { term, reports, write, report: (report: AiRunReport) => reports.push(report) };
}

it("OSC 7711 표지에서 nonce가 맞을 때만 입력 줄 뒤의 출력과 종료 코드를 보고하고, 입력 지점 앞의 표지는 무시한다", async () => {
  const { term, reports, write, report } = fixture();
  await write("old\r\n\x1b]7711;n1;9\x07$ ");
  watchAiRun(term, start(), report);
  expect(reports).toEqual([{ kind: "armed", alternate: false }]);
  await write("ls; printf '\\033]7711;n1;%s\\007' \"$?\"\r\n");
  await write("a.txt\r\nb.txt\r\n\x1b]7711;other;0\x07");
  expect(reports).toHaveLength(1);
  await write("\x1b]7711;n1;2\x07$ ");
  expect(reports[1]).toEqual({ kind: "exit", code: 2, output: "a.txt\nb.txt" });
  await write("\x1b]7711;n1;0\x07");
  expect(reports).toHaveLength(2);
  term.dispose();
});

it("텍스트 표지: 에코된 입력 줄은 표지로 인식되지 않고 출력 줄만 인식된다", async () => {
  for (const echo of [
    "ls; command printf '%s%s:%s\\n' __ZXT 'n1' \"$?\"",
    "try { ls } finally { Microsoft.PowerShell.Utility\\Write-Host ('__ZXT'+'n1:'+$(if($?){0}elseif($LASTEXITCODE){$LASTEXITCODE}else{1})) }",
  ]) {
    const { term, reports, write, report } = fixture();
    await write("__ZXTn1:5\r\n$ ");
    watchAiRun(term, start(), report);
    await write(`${echo}\r\n`);
    expect(reports).toHaveLength(1);
    await write("out1\r\nout2");
    expect(reports).toHaveLength(1);
    await write("__ZXTn1:3\r\n$ ");
    expect(reports[1]).toEqual({ kind: "exit", code: 3, output: "out1\nout2" });
    term.dispose();
  }
});

it("줄바꿈으로 나뉜 텍스트 표지와 다른 nonce의 텍스트 표지를 구별한다", async () => {
  const { term, reports, write, report } = fixture();
  watchAiRun(term, start("posix", "abcdef0123456789abcdef0123456789"), report);
  await write("cmd\r\n__ZXTffff0123456789abcdef0123456789:0\r\n");
  expect(reports).toHaveLength(1);
  await write(`${"x".repeat(50)}__ZXTabcdef0123456789abcdef0123456789:1\r\n`);
  expect(reports[1]).toMatchObject({ kind: "exit", code: 1 });
  term.dispose();
});

it("텍스트 표지는 개행이 온 뒤에만 받아 청크 경계에서 잘린 종료 코드를 쓰지 않는다", async () => {
  const { term, reports, write, report } = fixture();
  watchAiRun(term, start(), report);
  await write("cmd\r\nout\r\n__ZXTn1:12");
  expect(reports).toHaveLength(1);
  await write("7\r\n$ ");
  expect(reports[1]).toEqual({ kind: "exit", code: 127, output: "out" });
  term.dispose();
});

it("대체 화면이면 armed에 대체 화면을 보고하고 감시하지 않는다", async () => {
  const { term, reports, write, report } = fixture();
  await write("\x1b[?1049h");
  watchAiRun(term, start(), report);
  await write("\x1b]7711;n1;0\x07");
  expect(reports).toEqual([{ kind: "armed", alternate: true }]);
  term.dispose();
});

it("셸 종류 none은 출력이 1.5초 멈추면 종료 코드 없이 보고한다", async () => {
  const { term, reports, write, report } = fixture();
  const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
  watchAiRun(term, start("none"), report);
  await wait(1700);
  expect(reports).toHaveLength(1);
  await write("echo 12\r\n12\r\n");
  await wait(1000);
  await write("\x1b]7711;n1;0\x07> ");
  await wait(1000);
  expect(reports).toHaveLength(1);
  await vi.waitFor(() => expect(reports[1]).toEqual({ kind: "exit", code: null, output: "12\n>" }));
  term.dispose();
}, 10_000);

it("탭은 자기 세션 ID의 AI 실행만 받아 AI 실행 중을 표시하고 표지 보고를 Rust에 전달한다", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("matchMedia", () => ({ matches: false, addListener() {}, removeListener() {} }));
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(800);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  let emit: (event: AiRunEvent) => void = () => {};
  const stop = vi.fn();
  const open = vi.fn<LocalTerminalIpc["open"]>().mockResolvedValue("s1");
  const aiReport = vi.fn<NonNullable<LocalTerminalIpc["aiReport"]>>().mockResolvedValue(undefined);
  const ipc: LocalTerminalIpc = {
    open, input: vi.fn().mockResolvedValue(undefined), start: vi.fn().mockResolvedValue(undefined),
    ack: vi.fn().mockResolvedValue(undefined), resize: vi.fn().mockResolvedValue(undefined), close: async () => null,
    aiRuns: (listener) => { emit = listener; return stop; },
    aiReport,
  };
  const status = () => Array.from(host.querySelectorAll("[role=status]"), (node) => node.textContent);
  try {
    await act(async () => {
      root.render(<TerminalView active closing={false} focusRequested={false} label="로컬" ipc={ipc} />);
    });
    await vi.waitFor(() => expect(open).toHaveBeenCalled());
    const [, receive] = open.mock.calls[0];
    await act(async () => { await Promise.resolve(); });

    await act(async () => { emit({ ...start(), id: "other" }); });
    expect(status()).not.toContain("AI 실행 중");
    expect(aiReport).not.toHaveBeenCalled();

    await act(async () => { emit(start()); });
    expect(status()).toContain("AI 실행 중");
    expect(aiReport).toHaveBeenCalledWith("s1", "n1", { kind: "armed", alternate: false });

    await act(async () => { receive(Uint8Array.from(new TextEncoder().encode("ls\r\nok\r\n\x1b]7711;n1;0\x07")).buffer); });
    await vi.waitFor(() => expect(aiReport).toHaveBeenCalledWith("s1", "n1", { kind: "exit", code: 0, output: "ok" }));

    await act(async () => { emit({ ...start(), active: false }); });
    expect(status()).not.toContain("AI 실행 중");

    // 시간 초과로 끝 알림이 와도 감시는 남아 늦은 종료 표지를 보고한다.
    await act(async () => { emit(start("posix", "n2")); });
    await act(async () => { emit({ ...start("posix", "n2"), active: false }); });
    expect(status()).not.toContain("AI 실행 중");
    await act(async () => { receive(Uint8Array.from(new TextEncoder().encode("ssh\r\n__ZXTn2:0\r\n")).buffer); });
    await vi.waitFor(() => expect(aiReport).toHaveBeenCalledWith("s1", "n2", { kind: "exit", code: 0, output: "" }));
  } finally {
    await act(async () => { root.unmount(); });
    host.remove();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
  expect(stop).toHaveBeenCalled();
});
