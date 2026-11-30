// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AiPanel } from "./AiPanel";
import type { Settings } from "./settingsIpc";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
const empty: Settings = { providers: [], selected: null };
const saved: Settings = { providers: [{ id: "p", name: "사내", kind: "compatible", baseUrl: "https://ai.test/v1", keySaved: false, models: [] }], selected: null };
let root: Root;
let host: HTMLDivElement;
const button = (label: string) => [...host.querySelectorAll("button")].find(b => (b.getAttribute("aria-label") ?? b.textContent) === label)!;
const click = async (label: string) => { await act(async () => button(label).click()); };
async function fill(label: string, value: string) {
  const control = [...host.querySelectorAll("label")].find(node => node.firstChild?.textContent === label)!.control as HTMLInputElement | HTMLSelectElement;
  await act(async () => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(control), "value")!.set!.call(control, value);
    control.dispatchEvent(new Event(control.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
  });
}
async function open(settings: Settings) {
  invoke.mockResolvedValueOnce(settings);
  await act(async () => root.render(<AiPanel models={[]} targets={[]} proposals={[]} onSendChat={vi.fn()} onRequestProposal={vi.fn()} onDecideProposal={vi.fn()} />));
  await click("모델: 없음");
  expect([...host.querySelectorAll('[role="menuitem"]')].pop()?.textContent).toBe("모델 설정");
  await click("모델 설정");
  expect(invoke).toHaveBeenCalledWith("ai_settings_load", {});
}
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) { this.setAttribute("open", ""); },
    close(this: HTMLDialogElement) { this.removeAttribute("open"); },
  });
  invoke.mockReset();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

it("로컬 모델이 없어도 프로바이더를 추가하고 확인한 뒤 삭제한다", async () => {
  await open(empty);
  await click("프로바이더 추가");
  expect([...host.querySelectorAll("option")].map(o => o.textContent)).toEqual(["OpenAI", "OpenAI-Compatible", "Google", "Anthropic", "Ollama"]);
  await fill("종류", "compatible");
  await fill("이름", "사내");
  await fill("기본 URL", "https://ai.test/v1");
  invoke.mockResolvedValueOnce(saved);
  await click("프로바이더 저장");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_save", { provider: { name: "사내", kind: "compatible", baseUrl: "https://ai.test/v1" } });
  await click("삭제");
  await click("취소");
  expect(invoke).toHaveBeenCalledTimes(2);
  await click("삭제");
  invoke.mockResolvedValueOnce(empty);
  await click("삭제 확인");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_delete", { providerId: "p" });
  expect(host.querySelector("dialog")?.textContent).not.toContain("사내");
});

it("키 값 대신 네이티브 입력만 요청하고 조회된 모델의 윈도우를 정수로 저장한다", async () => {
  await open(saved);
  expect(host.textContent).toContain("API 키: 없음");
  expect(host.querySelector("dialog input")).toBeNull();
  const keyed = { ...saved, providers: [{ ...saved.providers[0], keySaved: true }] };
  invoke.mockResolvedValueOnce(keyed);
  await click("키 입력");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_key_set", { providerId: "p", remove: false });
  expect(host.textContent).toContain("API 키: 저장됨");
  invoke.mockRejectedValueOnce("HTTP 403");
  await click("목록 조회");
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("HTTP 403");
  const models = { ...keyed, providers: [{ ...keyed.providers[0], models: [{ id: "external", contextWindow: 8192 }] }] };
  invoke.mockResolvedValueOnce(models);
  await click("목록 조회");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_models", { providerId: "p" });
  await click("external 편집");
  expect(host.querySelectorAll("dialog input")[1]).toHaveProperty("value", "8192");
  await fill("컨텍스트 윈도우", "4x");
  expect(button("모델 저장").disabled).toBe(true);
  const invalidWindow = host.querySelector('input[aria-invalid="true"]')!;
  expect(document.getElementById(invalidWindow.getAttribute("aria-describedby")!)?.textContent).toContain("1~100,000,000");
  await fill("컨텍스트 윈도우", "128K");
  invoke.mockResolvedValueOnce({ ...keyed, providers: [{ ...keyed.providers[0], models: [{ id: "external", contextWindow: 128000 }] }] });
  await click("모델 저장");
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "p", model: "external", contextWindow: 128000 });
  expect(host.textContent).toContain("128000");
  await click("닫기");
  await click("모델: 없음");
  expect(host.querySelector('[role="menu"]')?.textContent).not.toContain("external");
});

it("저장된 선택을 열고 추가 폼에서 중복 ID의 저장을 막는다", async () => {
  const second = { ...saved.providers[0], id: "second", name: "두 번째", keySaved: null, models: [{ id: "existing", contextWindow: 8192 }] };
  await open({ providers: [...saved.providers, second], selected: { providerId: second.id, model: "existing" } });
  expect(host.querySelector("dialog select")).toHaveProperty("value", "second");
  expect(host.textContent).toContain("API 키: 확인 불가");
  await click("모델 추가");
  await fill("모델 ID", " existing ");
  await fill("컨텍스트 윈도우", "32K");
  expect(button("모델 저장").disabled).toBe(true);
  expect(host.textContent).toContain("이미 등록된 모델 ID");
  await act(async () => { host.querySelector("dialog form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })); });
  expect(invoke).toHaveBeenCalledTimes(1);
});

it("키 정리가 남아도 삭제 결과를 표시하고 설정을 다시 읽어 정리를 재시도한다", async () => {
  await open(saved);
  await click("삭제");
  invoke.mockResolvedValueOnce({ ...empty, keyCleanupPending: true });
  await click("삭제 확인");
  expect(host.querySelector("dialog")?.textContent).not.toContain("사내");
  expect(host.textContent).toContain("이전 API 키 삭제 대기 중");
  invoke.mockResolvedValueOnce(empty);
  await click("키 정리 다시 시도");
  expect(invoke).toHaveBeenLastCalledWith("ai_settings_load", {});
  expect(host.textContent).not.toContain("이전 API 키 삭제 대기 중");
});
