// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AiPanel } from "./AiPanel";
import type { ListedModel, Settings } from "./settingsIpc";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
const empty: Settings = { providers: [], selected: null };
const saved: Settings = { providers: [{ id: "p", name: "사내", kind: "compatible", baseUrl: "https://ai.test/v1", keySaved: false, models: [] }], selected: null };
const info = { context: 200_000, output: 32_000, toolCall: true, reasoning: false, attachment: true };
let root: Root;
let host: HTMLDivElement;
const button = (label: string) => [...host.querySelectorAll("button")].find(b => (b.getAttribute("aria-label") ?? b.textContent) === label)!;
const click = async (label: string) => { await act(async () => button(label).click()); };
const input = (label: string) => host.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!;
const field = (label: string) => [...host.querySelectorAll("label")].find(node => node.firstChild?.textContent === label)!.control as HTMLInputElement | HTMLSelectElement;
async function set(control: HTMLInputElement | HTMLSelectElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(control), "value")!.set!.call(control, value);
    control.dispatchEvent(new Event(control.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
  });
}
const fill = (label: string, value: string) => set(field(label), value);
async function open(settings: Settings) {
  invoke.mockResolvedValueOnce(settings);
  await act(async () => root.render(<AiPanel models={[]} targets={[]} proposals={[]} onSendChat={vi.fn()} onRequestProposal={vi.fn()} onDecideProposal={vi.fn()} />));
  await click("모델: 없음");
  expect(button("모델 설정")).toBeDefined();
  await click("모델 설정");
  expect(invoke).toHaveBeenCalledWith("ai_settings_load", {});
}
function withModels(models: Settings["providers"][number]["models"], base = saved): Settings {
  return { ...base, providers: [{ ...base.providers[0], models }] };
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
  expect(host.querySelector("dialog")?.textContent).toContain("프로바이더 없음");
  await click("프로바이더 추가");
  expect([...host.querySelectorAll("option")].map(o => o.textContent)).toEqual(["OpenAI", "OpenAI-Compatible", "Google", "Anthropic", "Ollama"]);
  await fill("종류", "compatible");
  await fill("이름", "사내");
  await fill("기본 URL", "https://ai.test/v1");
  invoke.mockResolvedValueOnce(saved);
  await click("프로바이더 저장");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_save", { provider: { name: "사내", kind: "compatible", baseUrl: "https://ai.test/v1" } });
  const nav = host.querySelector('nav[aria-label="프로바이더"]')!;
  expect(nav.querySelector("[aria-current]")?.textContent).toBe("사내OpenAI-Compatible · 0");
  expect(host.querySelector(".ai-settings-facts")?.textContent).toBe("종류OpenAI-CompatibleURLhttps://ai.test/v1API 키없음키 입력");
  await click("삭제");
  await click("취소");
  expect(invoke).toHaveBeenCalledTimes(2);
  await click("삭제");
  invoke.mockResolvedValueOnce(empty);
  await click("삭제 확인");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_delete", { providerId: "p" });
  expect(host.querySelector("dialog")?.textContent).not.toContain("사내");
});

it("조회한 모델을 검색해 여러 개 고르고 카탈로그 윈도우로 한 번에 추가한다", async () => {
  await open(withModels([{ id: "kept", contextWindow: 8192, manual: true, info: null }]));
  const keyed = withModels([{ id: "kept", contextWindow: 8192, manual: true, info: null }], { ...saved, providers: [{ ...saved.providers[0], keySaved: true }] });
  invoke.mockResolvedValueOnce(keyed);
  await click("키 입력");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_key_set", { providerId: "p", remove: false });
  expect(host.textContent).toContain("API 키저장됨");
  // 목록 조회는 설정을 바꾸지 않고 후보만 돌려준다.
  invoke.mockRejectedValueOnce("HTTP 403");
  await click("모델 추가");
  expect(invoke).toHaveBeenLastCalledWith("ai_provider_models", { providerId: "p" });
  expect(host.querySelector('[role="alert"]')?.textContent).toBe("HTTP 403");
  const listed: ListedModel[] = [
    { id: "kept", contextWindow: 128_000, info: null },
    { id: "vendor/claude-x", contextWindow: 200_000, info },
    { id: "vendor/gpt-mini", contextWindow: 131_072, info: { ...info, attachment: false } },
    { id: "plain", contextWindow: 32_768, info: null },
  ];
  invoke.mockResolvedValueOnce({ models: listed });
  await click("목록 조회");
  expect(host.querySelector('[role="alert"]')).toBeNull();
  const rows = () => [...host.querySelectorAll('ul[aria-label="조회된 모델"] li')];
  expect(rows().map(row => row.textContent)).toEqual(["kept128K등록됨", "vendor/claude-x도구이미지200K", "vendor/gpt-mini도구128K", "plain32K"]);
  expect(rows()[0].querySelector("input")).toHaveProperty("disabled", true);
  await set(input("모델 검색"), "vendor");
  expect(rows()).toHaveLength(2);
  expect(button("선택 추가").disabled).toBe(true);
  for (const row of rows()) await act(async () => row.querySelector("input")!.click());
  await set(input("모델 검색"), "");
  await act(async () => rows()[3].querySelector("input")!.click());
  invoke.mockResolvedValueOnce(withModels([{ id: "kept", contextWindow: 8192, manual: true, info: null },
    { id: "vendor/claude-x", contextWindow: 200_000, manual: false, info }], keyed));
  await click("선택 추가 (3)");
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "p", remove: [], models: [
    { id: "vendor/claude-x", contextWindow: 200_000, manual: false },
    { id: "vendor/gpt-mini", contextWindow: 131_072, manual: false },
    { id: "plain", contextWindow: 32_768, manual: false },
  ] });
  expect(host.querySelector('section[aria-label="모델 추가"]')).toBeNull();
  expect([...host.querySelectorAll('ul[aria-label="등록 모델"] li')].map(row => row.querySelector(".ai-model-context")?.textContent))
    .toEqual(["8K 수동", "200K"]);
});

it("직접 입력한 ID의 윈도우를 조회 값으로 채우고 중복과 잘못된 값을 막는다", async () => {
  const second = { ...saved.providers[0], id: "second", name: "두 번째", keySaved: null, models: [{ id: "existing", contextWindow: 8192 }] };
  await open({ providers: [...saved.providers, second], selected: { providerId: second.id, model: "existing" } });
  expect(host.querySelector('nav [aria-current]')?.textContent).toContain("두 번째");
  expect(host.textContent).toContain("API 키확인 불가");
  invoke.mockResolvedValueOnce({ models: [{ id: "listed", contextWindow: 65_536, info: null }] });
  await click("모델 추가");
  await fill("모델 ID", " existing ");
  expect(button("ID로 추가").disabled).toBe(true);
  expect(host.textContent).toContain("이미 등록된 모델 ID");
  await fill("모델 ID", "listed");
  expect(field("컨텍스트 윈도우")).toHaveProperty("value", "65536");
  await fill("컨텍스트 윈도우", "4x");
  expect(button("ID로 추가").disabled).toBe(true);
  const invalid = host.querySelector('form[aria-label="ID로 추가"] input[aria-invalid="true"]')!;
  expect(document.getElementById(invalid.getAttribute("aria-describedby")!)?.textContent).toContain("1~100,000,000");
  await fill("컨텍스트 윈도우", "");
  await fill("모델 ID", "unknown");
  invoke.mockResolvedValueOnce({ providers: [saved.providers[0], { ...second, models: [...second.models, { id: "unknown", contextWindow: 128_000 }] }], selected: null });
  await click("ID로 추가");
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "second", remove: [], models: [{ id: "unknown", contextWindow: null, manual: false }] });
  expect(host.querySelector('section[aria-label="모델 추가"]')).toBeNull();
});

it("등록 모델의 윈도우를 고치면 수동으로 저장하고 기본값으로 되돌리거나 제거한다", async () => {
  await open(withModels([{ id: "m", contextWindow: 200_000, manual: false, info }]));
  expect(button("m 기본값").disabled).toBe(true);
  await set(input("m 컨텍스트 윈도우"), "4x");
  expect(input("m 컨텍스트 윈도우").getAttribute("aria-invalid")).toBe("true");
  await act(async () => input("m 컨텍스트 윈도우").dispatchEvent(new FocusEvent("focusout", { bubbles: true })));
  expect(invoke).toHaveBeenCalledTimes(1);
  await set(input("m 컨텍스트 윈도우"), "64K");
  invoke.mockResolvedValueOnce(withModels([{ id: "m", contextWindow: 64_000, manual: true, info }]));
  await act(async () => input("m 컨텍스트 윈도우").dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "p", remove: [], models: [{ id: "m", contextWindow: 64_000, manual: true }] });
  expect(host.querySelector(".ai-model-context")?.textContent).toBe("64K 수동");
  expect(input("m 컨텍스트 윈도우").value).toBe("64000");
  invoke.mockResolvedValueOnce(withModels([{ id: "m", contextWindow: 200_000, manual: false, info }]));
  await click("m 기본값");
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "p", remove: [], models: [{ id: "m", contextWindow: null, manual: false }] });
  expect(host.querySelector(".ai-model-context")?.textContent).toBe("200K");
  invoke.mockResolvedValueOnce(withModels([]));
  await click("m 제거");
  expect(invoke).toHaveBeenLastCalledWith("ai_model_save", { providerId: "p", remove: ["m"], models: [] });
  expect(host.querySelectorAll('ul[aria-label="등록 모델"] li')).toHaveLength(0);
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
