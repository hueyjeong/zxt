// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SettingsDialog } from "./SettingsDialog";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", async original => ({ ...await original<object>(), isTauri: () => false, invoke: mocks.invoke }));

const preview = { id: 7, items: [{ item: "connections", added: 2, conflicts: 1 }, { item: "settings", added: 0, conflicts: 1 }],
  allowRules: ["run:git status", "mcp:fx__echo"], referenced: ["개발 서버"] };
let host: HTMLDivElement;
let root: Root;
let replies: Record<string, unknown>;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  replies = { transfer_export: { file: "zxt.age", files: 12, secrets: 3, skipped: ["skills/bin/tool.exe"] }, transfer_preview: preview,
    transfer_apply: { backup: "transfer-backup-1" }, transfer_cancel: null };
  mocks.invoke.mockReset().mockImplementation(async (command: string) => {
    const reply = replies[command];
    if (reply instanceof Error) throw reply.message;
    return reply;
  });
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); vi.unstubAllGlobals(); });

async function open() {
  await act(async () => root.render(<SettingsDialog initialTab="transfer" onClose={() => {}} />));
}
const box = (label: string) => [...host.querySelectorAll("label")].find(l => l.textContent === label)!.querySelector("input")!;
const button = (label: string) => [...host.querySelectorAll("button")].find(b => b.textContent === label)!;
const click = (element: HTMLElement) => act(async () => element.click());
const calls = (command: string) => mocks.invoke.mock.calls.filter(([name]) => name === command).map(([, args]) => args);

it("암호화를 끄면 세 항목이 꺼지고 잠기며, 내보내기 인자와 결과를 보인다", async () => {
  await open();
  for (const label of ["MCP 설정", "대화", "저장된 비밀번호·API 키"]) expect(box(label).disabled).toBe(true);
  await click(box("비밀번호로 암호화"));
  await click(box("대화"));
  await click(box("저장된 비밀번호·API 키"));
  await click(box("터널"));
  await click(button("내보내기"));
  expect(calls("transfer_export")).toEqual([{ items: ["connections", "ai", "settings", "agent", "conversations", "secrets"], encrypt: true }]);
  expect(host.querySelector(".settings-result")?.textContent).toBe("파일zxt.age파일 수12비밀 수3");
  expect(host.textContent).toContain("넣지 못한 파일skills/bin/tool.exe");
  await click(box("비밀번호로 암호화"));
  for (const label of ["MCP 설정", "대화", "저장된 비밀번호·API 키"]) {
    expect(box(label).disabled).toBe(true);
    expect(box(label).checked).toBe(false);
  }
  replies.transfer_export = null;
  await click(button("내보내기"));
  expect(calls("transfer_export")[1]).toEqual({ items: ["connections", "ai", "settings", "agent"], encrypt: false });
  expect(host.querySelector(".settings-result")?.textContent).toBe("파일zxt.age파일 수12비밀 수3");
  replies.transfer_export = new Error("비밀번호는 12자 이상입니다");
  await click(button("내보내기"));
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("비밀번호는 12자 이상입니다");
  expect(host.querySelector(".settings-result")).toBeNull();
  expect(host.querySelector('[role="status"]')).toBeNull();
});

it("가져오기 요약을 보이고 고른 충돌 처리로 적용한 뒤 백업과 다시 읽기를 한다", async () => {
  const focus = vi.fn();
  window.addEventListener("focus", focus);
  await open();
  await click(button("가져오기"));
  expect([...host.querySelectorAll("tbody tr")].map(tr => [...tr.children].map(td => td.textContent)))
    .toEqual([["연결·그룹", "2", "1"], ["설정·테마", "0", "1"]]);
  expect(host.textContent).toContain("허용 규칙 2개");
  expect([...host.querySelectorAll("code")].map(code => code.textContent)).toEqual(["run:git status", "mcp:fx__echo"]);
  expect(host.textContent).toContain("경로가 끊기는 연결개발 서버");
  expect(box("건너뛰기").checked).toBe(true);
  await click(box("덮어쓰기"));
  await click(button("적용"));
  expect(calls("transfer_apply")).toEqual([{ id: 7, overwrite: true }]);
  expect(host.textContent).toContain("백업transfer-backup-1");
  expect(focus).toHaveBeenCalled();
  window.removeEventListener("focus", focus);
  act(() => root.unmount());
  root = createRoot(host);
  expect(calls("transfer_cancel")).toEqual([]);
});

it("취소하거나 창을 닫으면 미리 보기를 버리고 오류는 받은 문구 그대로 보인다", async () => {
  await open();
  await click(button("가져오기"));
  await click(button("취소"));
  expect(calls("transfer_cancel")).toEqual([{ id: 7 }]);
  expect(host.querySelector("table")).toBeNull();
  await click(button("가져오기"));
  act(() => root.unmount());
  expect(calls("transfer_cancel")).toEqual([{ id: 7 }, { id: 7 }]);
  root = createRoot(host);
  await open();
  replies.transfer_preview = new Error("파일 형식을 알 수 없습니다");
  await click(button("가져오기"));
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("파일 형식을 알 수 없습니다");
  replies.transfer_preview = null;
  await click(button("가져오기"));
  expect(host.querySelector("table")).toBeNull();
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

it("진행 중에는 닫기, Esc, 탭 전환을 막고 끝나면 푼다", async () => {
  const onClose = vi.fn();
  const late = deferred<unknown>();
  replies.transfer_preview = late.promise;
  await act(async () => root.render(<SettingsDialog initialTab="transfer" onClose={onClose} />));
  await click(button("가져오기"));
  expect(button("닫기").disabled).toBe(true);
  expect(button("모양").disabled).toBe(true);
  act(() => { host.querySelector("dialog")!.dispatchEvent(new Event("cancel", { cancelable: true })); });
  await click(button("닫기"));
  expect(onClose).not.toHaveBeenCalled();
  await act(async () => late.resolve(preview));
  expect(button("닫기").disabled).toBe(false);
  expect(button("모양").disabled).toBe(false);
  act(() => { host.querySelector("dialog")!.dispatchEvent(new Event("cancel", { cancelable: true })); });
  expect(onClose).toHaveBeenCalledOnce();
});

it("패널이 사라진 뒤 도착한 미리 보기는 바로 버린다", async () => {
  const late = deferred<unknown>();
  replies.transfer_preview = late.promise;
  await open();
  await click(button("가져오기"));
  act(() => root.unmount());
  expect(calls("transfer_cancel")).toEqual([]);
  await act(async () => late.resolve(preview));
  expect(calls("transfer_cancel")).toEqual([{ id: 7 }]);
  root = createRoot(host);
});

it("적용이 실패하면 받은 문구를 보이고 미리 보기를 닫는다", async () => {
  replies.transfer_apply = new Error("적용 실패: 되돌리지 못한 파일: settings.json · 백업: transfer-backup-2");
  await open();
  await click(button("가져오기"));
  await click(button("적용"));
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("적용 실패: 되돌리지 못한 파일: settings.json · 백업: transfer-backup-2");
  expect(host.querySelector("table")).toBeNull();
  expect(button("닫기").disabled).toBe(false);
  act(() => root.unmount());
  expect(calls("transfer_cancel")).toEqual([]);
  root = createRoot(host);
});
