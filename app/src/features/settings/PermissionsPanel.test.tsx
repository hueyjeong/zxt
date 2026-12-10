// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SettingsDialog } from "./SettingsDialog";
import { loadSettings, type RawSettings } from "./settings";

const mocks = vi.hoisted(() => ({ invoke: vi.fn(), events: new Map<string, (event: { payload: unknown }) => void>() }));
vi.mock("@tauri-apps/api/core", async original => ({ ...await original<object>(), isTauri: () => true, invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => { mocks.events.set(name, handler); return () => {}; }),
}));

let file: RawSettings;
const changed = (settings: RawSettings) => act(async () => { mocks.events.get("settings-changed")?.({ payload: { settings } }); });

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  file = { permissions: { mode: "readAuto", allow: [{ pattern: "run:git status", target: "t1" }, { pattern: "run:ls *" }],
    deny: [{ pattern: "run:rm *", target: "gone" }] } };
  mocks.invoke.mockImplementation(async (command: string, args?: { patch: { permissions: RawSettings } }) => {
    if (command === "settings_get") return { settings: file };
    if (command === "settings_themes") return [];
    if (command === "ai_extensions") return { instructions: null, candidates: [], skills: [] };
    if (command === "connections_load") return { version: 2, groups: [], targets: [{ revision: 1, profile: { id: "t1", displayName: "웹 서버" } }] };
    if (command === "settings_update") {
      file = { ...file, permissions: { ...file.permissions as RawSettings, ...args!.patch.permissions } };
      return { settings: file };
    }
    throw new Error(command);
  });
});

afterEach(async () => {
  await changed({});
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

async function open() {
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  await loadSettings();
  await changed(file);
  const host = document.body.appendChild(document.createElement("div"));
  await act(async () => createRoot(host).render(<SettingsDialog onClose={() => {}} />));
  await act(async () => [...host.querySelectorAll("button")].find(b => b.textContent === "권한")!.click());
  return host;
}
const rows = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll(`section[aria-label="${label}"] li`)].map(li => [...li.querySelectorAll(":scope > code, :scope > span")].map(e => e.textContent));

it("규칙을 패턴과 대상 이름으로 보이고 삭제하면 그 항목을 뺀 배열을 저장한다", async () => {
  const host = await open();
  expect(rows(host, "허용")).toEqual([["run:git status", "웹 서버"], ["run:ls *", "모든 대상"]]);
  expect(rows(host, "확인")).toEqual([]);
  expect(rows(host, "거부")).toEqual([["run:rm *", "gone"]]);
  await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="허용 규칙 run:git status 삭제"]')!.click());
  expect(mocks.invoke).not.toHaveBeenCalledWith("settings_update", expect.anything());
  const dialog = document.querySelector("dialog.delete-dialog")!;
  expect(dialog.querySelector("h2")?.textContent).toBe("run:git status · 웹 서버");
  await act(async () => [...dialog.querySelectorAll("button")].find(b => b.textContent === "삭제")!.click());
  expect(mocks.invoke).toHaveBeenCalledWith("settings_update", { patch: { permissions: { allow: [{ pattern: "run:ls *" }] } } });
  expect(rows(host, "허용")).toEqual([["run:ls *", "모든 대상"]]);
});

it("실행 모드는 AI 패널과 같은 permissions.mode 값을 읽고 쓴다", async () => {
  const host = await open();
  const select = host.querySelector<HTMLSelectElement>("select")!;
  expect(select.value).toBe("readAuto");
  // AI 패널의 모드 칩이 저장한 값이 설정 화면에 반영된다.
  await changed({ permissions: { mode: "fullAuto" } });
  expect(select.value).toBe("fullAuto");
  await act(async () => { select.value = "ask"; select.dispatchEvent(new Event("change", { bubbles: true })); });
  expect(mocks.invoke).toHaveBeenCalledWith("settings_update", { patch: { permissions: { mode: "ask" } } });
});

it("형식이 틀린 규칙과 배열이 아닌 값도 화면을 내리지 않고 형식 오류로 보이며 지울 수 있다", async () => {
  file = { permissions: { allow: [null, "run:ls", { pattern: "ls" }, { pattern: 3 }, { pattern: "run: *" }, { pattern: "run:git *", target: 7 }], ask: "x" } };
  const host = await open();
  expect(rows(host, "허용")).toEqual([["null", "형식 오류"], ['"run:ls"', "형식 오류"], ["ls", "형식 오류"], ['{"pattern":3}', "형식 오류"],
    ["run: *", "형식 오류"], ["run:git *", "모든 대상"]]);
  expect(rows(host, "확인")).toEqual([]);
  await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="허용 규칙 null 삭제"]')!.click());
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>("dialog.delete-dialog button")].find(b => b.textContent === "삭제")!.click());
  expect(mocks.invoke).toHaveBeenCalledWith("settings_update", { patch: { permissions: { allow: ["run:ls", { pattern: "ls" }, { pattern: 3 }, { pattern: "run: *" }, { pattern: "run:git *", target: 7 }] } } });
  expect(rows(host, "허용")).toHaveLength(5);
});

it("탭이 열린 뒤 더해진 규칙이 보이고 접속 이름을 읽지 못하면 ID와 실패 상태를 보인다", async () => {
  const base = mocks.invoke.getMockImplementation()!;
  mocks.invoke.mockImplementation(async (command: string, args?: unknown) => command === "connections_load" ? Promise.reject("접속 파일 잠김") : base(command, args));
  const host = await open();
  await changed({ permissions: { allow: [{ pattern: "run:git status", target: "t1" }], ask: [{ pattern: "run:df -h" }] } });
  expect(rows(host, "허용")).toEqual([["run:git status", "t1"]]);
  expect(rows(host, "확인")).toEqual([["run:df -h", "모든 대상"]]);
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("접속 이름 읽기 실패: 접속 파일 잠김");
});

it("내장 로컬 대상의 규칙은 AI 패널과 같은 이름 내 PC로 보인다", async () => {
  file = { permissions: { allow: [{ pattern: "run:Get-Date", target: "local" }] } };
  const host = await open();
  expect(rows(host, "허용")).toEqual([["run:Get-Date", "내 PC"]]);
});

it("항상 허용으로 저장한 mcp: 규칙은 대상 MCP로 보이고 Rust가 버리는 형식은 형식 오류다", async () => {
  const valid = ["mcp:fx__echo", "mcp:fx__*", "mcp:fx__"];
  const invalid = ["mcp:prod", "mcp:__echo", "mcp:fx*", "mcp:*", "mcp:fx__*__*"];
  file = { permissions: { allow: [...valid, ...invalid].map(pattern => ({ pattern })) } };
  const host = await open();
  expect(rows(host, "허용")).toEqual([...valid.map(p => [p, "MCP"]), ...invalid.map(p => [p, "형식 오류"])]);
});
