// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TerminalView } from "./TerminalView";
import type { LocalTerminalIpc } from "./session";

const settings = vi.hoisted(() => ({ value: {} as Record<string, unknown> }));
vi.mock("../settings/settings", async (original) => ({
  ...await original<typeof import("../settings/settings")>(), useSettings: () => settings.value,
}));

vi.hoisted(() => {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
});

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("matchMedia", () => ({ matches: false, addListener() { }, removeListener() { } }));
  vi.stubGlobal("ResizeObserver", class { observe() { } disconnect() { } });
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(800);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  host.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function terminalIpc(open: LocalTerminalIpc["open"]): LocalTerminalIpc {
  return {
    open, input: vi.fn().mockResolvedValue(undefined), start: vi.fn().mockResolvedValue(undefined),
    ack: vi.fn().mockResolvedValue(undefined), resize: vi.fn().mockResolvedValue(undefined), close: async () => null,
  };
}

const button = (label: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
const texts = (role: string) => [...host.querySelectorAll(`[role="${role}"]`)].map(node => node.textContent);

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

const ITEM = "21eb36c3-234d-439d-9e1f-1d3cc5ba8125";

async function rejectedTab(vaultItem?: string) {
  settings.value = vaultItem ? { profiles: { server: { vaultItem } } } : {};
  const receivers: Parameters<LocalTerminalIpc["open"]>[1][] = [];
  const open = vi.fn<LocalTerminalIpc["open"]>(async (_, receive) => { receivers.push(receive); return `ssh-${receivers.length}`; });
  const vaultReimport = vi.fn(async () => true);
  await act(async () => {
    root.render(<TerminalView active focusRequested={false} label="SSH" targetId="server" ssh ipc={terminalIpc(open)} vaultReimport={vaultReimport} />);
  });
  await act(async () => { receivers[0]({ kind: "auth_rejected" }); });
  return { open, vaultReimport };
}

it("저장 비밀번호 인증 실패와 금고 항목 기록이 있으면 다시 가져온 뒤 다시 접속한다", async () => {
  const { open, vaultReimport } = await rejectedTab(ITEM);
  expect(texts("status")).toContain("단절: 저장 비밀번호 인증 실패");
  await act(async () => { button("금고에서 다시 가져오기")!.click(); });
  expect(vaultReimport).toHaveBeenCalledWith("server");
  expect(open).toHaveBeenCalledTimes(2);
});

it("금고 항목 기록이 없으면 인증 실패만 보이고 다시 가져오기 버튼은 없다", async () => {
  await rejectedTab();
  expect(texts("status")).toContain("단절: 저장 비밀번호 인증 실패");
  expect(button("금고에서 다시 가져오기")).toBeNull();
});

it("인증 실패가 아닌 단절에는 금고 항목 기록이 있어도 버튼이 없다", async () => {
  settings.value = { profiles: { server: { vaultItem: ITEM } } };
  let receive!: Parameters<LocalTerminalIpc["open"]>[1];
  const open = vi.fn<LocalTerminalIpc["open"]>(async (_, next) => { receive = next; return "ssh-1"; });
  await act(async () => {
    root.render(<TerminalView active focusRequested={false} label="SSH" targetId="server" ssh ipc={terminalIpc(open)} />);
  });
  await act(async () => { receive({ kind: "exited", value: 255 }); });
  expect(button("금고에서 다시 가져오기")).toBeNull();
});

it("다시 가져오는 동안 버튼을 막고 취소하면 상태로 보인다", async () => {
  settings.value = { profiles: { server: { vaultItem: ITEM } } };
  let receive!: Parameters<LocalTerminalIpc["open"]>[1];
  const open = vi.fn<LocalTerminalIpc["open"]>(async (_, next) => { receive = next; return "ssh-1"; });
  const pending = deferred<boolean>();
  const vaultReimport = vi.fn(() => pending.promise);
  await act(async () => {
    root.render(<TerminalView active focusRequested={false} label="SSH" targetId="server" ssh ipc={terminalIpc(open)} vaultReimport={vaultReimport} />);
  });
  await act(async () => { receive({ kind: "auth_rejected" }); });
  await act(async () => { button("금고에서 다시 가져오기")!.click(); });
  expect(button("금고에서 다시 가져오기")!.disabled).toBe(true);
  expect(texts("status")).toContain("가져오는 중");
  await act(async () => { button("금고에서 다시 가져오기")!.click(); });
  expect(vaultReimport).toHaveBeenCalledTimes(1);
  await act(async () => { pending.resolve(false); });
  expect(texts("status")).toContain("가져오기 취소됨");
  expect(button("금고에서 다시 가져오기")!.disabled).toBe(false);
  expect(open).toHaveBeenCalledTimes(1);
});

it("같은 대상의 다른 탭에서 가져오면 인증에 실패한 이 탭도 다시 접속한다", async () => {
  settings.value = { profiles: { server: { vaultItem: ITEM } } };
  const { open } = await rejectedTab(ITEM);
  await act(async () => { window.dispatchEvent(new CustomEvent("zxt-vault-reimported", { detail: "other" })); });
  expect(open).toHaveBeenCalledTimes(1);
  await act(async () => { window.dispatchEvent(new CustomEvent("zxt-vault-reimported", { detail: "server" })); });
  expect(open).toHaveBeenCalledTimes(2);
});
