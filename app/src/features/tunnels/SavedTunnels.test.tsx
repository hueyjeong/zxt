// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { SavedTarget } from "../connections/profiles";
import { SavedTunnels } from "./SavedTunnels";
import type { SavedTunnel } from "./tunnelIpc";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

let host: HTMLDivElement;
let root: Root;
let list: SavedTunnel[];
const ipc = {
  list: vi.fn(async () => list),
  save: vi.fn(async (): Promise<object | null> => ({})),
  delete: vi.fn(async () => null),
  start: vi.fn(async () => null),
  stop: vi.fn(async () => null),
  autostart: vi.fn(async () => null),
};

const ssh = (id: string, displayName: string, auth: Extract<SavedTarget, { defaultMethod: "ssh" }>["ssh"]["auth"]): SavedTarget => ({
  id, displayName, defaultMethod: "ssh",
  ssh: { host: "dev.example.test", port: 22, account: "deploy", transport: { kind: "direct" }, auth },
});
const targets: SavedTarget[] = [
  ssh("pw", "비밀번호 서버", { kind: "savedPassword" }),
  ssh("manual", "직접 입력 서버", { kind: "manualPassword" }),
  { ...ssh("over-ssm", "SSM 경유 서버", { kind: "agent", publicKeyPath: "/keys/client.pub" }), ssh: {
    host: "dev.example.test", port: 22, account: "deploy", auth: { kind: "agent", publicKeyPath: "/keys/client.pub" },
    transport: { kind: "ssm", profile: "sso", region: "ap-northeast-2", instanceId: "i-0123456789abcdef0" } } } as SavedTarget,
  { id: "node", displayName: "SSM 노드", defaultMethod: "ssm", ssm: { profile: "sso", region: "ap-northeast-2", instanceId: "i-0123456789abcdef0" } },
  { id: "local", displayName: "내 셸", defaultMethod: "local", local: { shell: "bash", startDirectory: "/" } },
];
const tunnel = (id: string, state: SavedTunnel["state"], error: string | null = null): SavedTunnel => ({
  id, targetId: "pw", host: "10.0.0.5", remotePort: 5432, localPort: 15432, autoStart: false, state, error,
});

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) { this.setAttribute("open", ""); },
    close(this: HTMLDialogElement) { this.removeAttribute("open"); },
  });
  list = [];
  for (const mock of Object.values(ipc)) mock.mockClear();
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const button = (label: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!;
const rowButtons = (index: number) => [...host.querySelectorAll("li")[index].querySelectorAll("button")]
  .map(item => [item.getAttribute("aria-label"), item.disabled]);
const field = (label: string) => [...host.querySelectorAll("form label")]
  .find(item => item.firstChild?.textContent === label || item.textContent === label)!
  .querySelector<HTMLInputElement & HTMLSelectElement>("input, select")!;

async function render() {
  await act(async () => root.render(<SavedTunnels targets={targets} ipc={ipc} />));
}

async function type(input: HTMLInputElement | HTMLSelectElement, value: string) {
  await act(async () => {
    const prototype = input instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event(input instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
  });
}

async function click(element: HTMLElement) {
  await act(async () => element.click());
}

it("필수 입력을 채워야 저장하고 승인 창에서 취소하면 폼을 유지한다", async () => {
  await render();
  expect(host.querySelector("h2")?.textContent).toBe("터널");
  await click(button("터널 추가"));
  expect(button("터널 추가").disabled).toBe(true);
  expect([...host.querySelectorAll("form label")].map(label => label.querySelector("select") ? label.firstChild?.textContent : label.textContent))
    .toEqual(["접속 정보", "IP", "원격 포트", "로컬 포트", "자동 시작"]);
  // 직접 입력 비밀번호 SSH와 로컬 대상은 고를 수 없다. SSM 경유 SSH는 고를 수 있다.
  expect([...field("접속 정보").options].map(option => option.value)).toEqual(["pw", "over-ssm", "node"]);
  const save = [...host.querySelectorAll<HTMLButtonElement>("form button")].find(item => item.textContent === "저장")!;
  expect(save.disabled).toBe(true);
  await type(field("IP"), "10.0.0.5");
  await type(field("원격 포트"), "5432");
  expect(save.disabled).toBe(true);
  await type(field("로컬 포트"), "70000");
  expect(save.disabled).toBe(true);
  await type(field("로컬 포트"), "15432");
  await type(field("접속 정보"), "node");
  await click(field("자동 시작"));
  expect(save.disabled).toBe(false);

  ipc.save.mockResolvedValueOnce(null);
  await click(save);
  expect(ipc.save).toHaveBeenCalledWith({ id: null, targetId: "node", host: "10.0.0.5", remotePort: 5432, localPort: 15432, autoStart: true });
  expect(host.querySelector("form")).not.toBeNull();
  ipc.save.mockRejectedValueOnce("승인된 SSH 접속 설정이 변경되었습니다");
  await click(save);
  expect(host.querySelector("form [role=alert]")?.textContent).toBe("승인된 SSH 접속 설정이 변경되었습니다");
  await click(save);
  expect(host.querySelector("form")).toBeNull();
});

it("행마다 경로와 상태를 보이고 실행 중에는 수정을 막는다", async () => {
  list = [tunnel("a", "stopped"), tunnel("b", "ready"), tunnel("c", "failed", "포트 사용 중"), tunnel("d", "approval"),
    { ...tunnel("e", "missing"), targetId: "gone", host: "::1" }];
  await render();
  expect([...host.querySelectorAll(".saved-tunnel-route")].map(item => item.textContent)).toEqual([
    "비밀번호 서버 · 127.0.0.1:15432 → 10.0.0.5:5432", "비밀번호 서버 · 127.0.0.1:15432 → 10.0.0.5:5432",
    "비밀번호 서버 · 127.0.0.1:15432 → 10.0.0.5:5432", "비밀번호 서버 · 127.0.0.1:15432 → 10.0.0.5:5432",
    "gone · 127.0.0.1:15432 → [::1]:5432",
  ]);
  expect([...host.querySelectorAll("li [role=status]")].map(item => item.textContent))
    .toEqual(["꺼짐", "수신 준비됨", "실패: 포트 사용 중", "승인 필요", "대상 없음"]);
  expect(rowButtons(0)).toEqual([["켜기", false], ["수정", false], ["삭제", false]]);
  expect(rowButtons(1)).toEqual([["끄기", false], ["수정", true], ["삭제", false]]);
  await click(host.querySelectorAll("li")[0].querySelector<HTMLButtonElement>('[aria-label="켜기"]')!);
  expect(ipc.start).toHaveBeenCalledWith("a");
  await click(host.querySelectorAll("li")[1].querySelector<HTMLButtonElement>('[aria-label="끄기"]')!);
  expect(ipc.stop).toHaveBeenCalledWith("b");

  // 수정은 저장한 값으로 폼을 채우고 같은 ID로 저장한다.
  await click(host.querySelectorAll("li")[3].querySelector<HTMLButtonElement>('[aria-label="수정"]')!);
  expect(host.querySelector("form")?.getAttribute("aria-label")).toBe("터널 수정");
  expect([field("접속 정보").value, field("IP").value, field("원격 포트").value, field("로컬 포트").value])
    .toEqual(["pw", "10.0.0.5", "5432", "15432"]);
  await type(field("원격 포트"), "5433");
  await click([...host.querySelectorAll<HTMLButtonElement>("form button")].find(item => item.textContent === "저장")!);
  expect(ipc.save).toHaveBeenCalledWith({ id: "d", targetId: "pw", host: "10.0.0.5", remotePort: 5433, localPort: 15432, autoStart: false });
});

it("삭제는 확인 창에서 삭제를 눌렀을 때만 지운다", async () => {
  list = [tunnel("a", "stopped")];
  await render();
  await click(button("삭제"));
  const dialog = () => host.querySelector("dialog");
  expect(dialog()?.querySelector("h2")?.textContent).toBe("비밀번호 서버 · 127.0.0.1:15432 → 10.0.0.5:5432");
  expect([...dialog()!.querySelectorAll("button")].map(item => item.textContent)).toEqual(["삭제", "취소"]);
  await click([...dialog()!.querySelectorAll("button")].find(item => item.textContent === "취소")!);
  expect(dialog()).toBeNull();
  expect(ipc.delete).not.toHaveBeenCalled();
  await click(button("삭제"));
  await click([...dialog()!.querySelectorAll("button")].find(item => item.textContent === "삭제")!);
  expect(ipc.delete).toHaveBeenCalledWith("a");
  expect(dialog()).toBeNull();
});

it("상태를 1초마다 조회한다", async () => {
  vi.useFakeTimers();
  list = [tunnel("a", "starting")];
  await render();
  expect(host.querySelector("li [role=status]")?.textContent).toBe("시작 중");
  expect(ipc.list).toHaveBeenCalledTimes(1);
  list = [tunnel("a", "ready")];
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(ipc.list).toHaveBeenCalledTimes(2);
  expect(host.querySelector("li [role=status]")?.textContent).toBe("수신 준비됨");
  ipc.list.mockRejectedValueOnce("프로필 읽기: 실패");
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(host.querySelector(".saved-tunnels > [role=alert]")?.textContent).toBe("프로필 읽기: 실패");
});
