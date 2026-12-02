// @vitest-environment jsdom
import { act, useRef, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ModelPicker, type PickerModel } from "./ModelPicker";

const info = { context: 200_000, output: 64_000, toolCall: true, reasoning: true, attachment: false };
const models: PickerModel[] = [
  { key: "a", id: "claude-x", label: "업무 · claude-x", group: "업무", contextWindow: 200_000, info },
  { key: "b", id: "gpt-small", label: "개인 · gpt-small", group: "개인", contextWindow: 131_072, info: { ...info, reasoning: false, attachment: true } },
  { key: "c", id: "gpt-large", label: "업무 · gpt-large", group: "업무", contextWindow: 1_000_000, info: null },
  { key: "local:latest", id: "local:latest", label: "local:latest", group: "로컬 Ollama" },
];
let host: HTMLDivElement;
let root: Root;
let onSelect: ReturnType<typeof vi.fn<(key: string) => void>>;
let onSettings: ReturnType<typeof vi.fn<() => void>>;
let scrolled: string[];

function Harness({ selected }: { selected: string }) {
  const anchor = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(true);
  return <>
    <button type="button" ref={anchor} onClick={() => setOpen(true)}>모델</button>
    {open && <ModelPicker anchor={anchor} models={models} selected={selected} onSelect={onSelect} onSettings={onSettings} onClose={() => setOpen(false)} />}
  </>;
}

async function render(selected = "") {
  await act(async () => { root.render(<Harness selected={selected} />); });
}

const search = () => host.querySelector<HTMLInputElement>('input[aria-label="모델 검색"]')!;
const options = () => [...host.querySelectorAll<HTMLElement>('[role="option"]')];
const active = () => host.querySelector<HTMLElement>('[role="option"][data-active]')?.getAttribute("aria-label");

async function key(name: string) {
  await act(async () => { search().dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true })); });
}

async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search(), value);
    search().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  onSelect = vi.fn();
  onSettings = vi.fn();
  scrolled = [];
  Element.prototype.scrollIntoView = function (this: Element) { scrolled.push(this.getAttribute("aria-label") ?? ""); };
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  host.remove();
  delete (Element.prototype as Partial<Element>).scrollIntoView;
  vi.unstubAllGlobals();
});

it("검색 입력에 포커스를 두고 프로바이더별로 묶어 컨텍스트와 기능 배지를 보여 준다", async () => {
  await render("b");
  expect(document.activeElement).toBe(search());
  expect([...host.querySelectorAll('[role="group"]')].map((group) => group.getAttribute("aria-label"))).toEqual(["업무", "개인", "로컬 Ollama"]);
  expect(options().map((option) => option.getAttribute("aria-label"))).toEqual(["업무 · claude-x", "업무 · gpt-large", "개인 · gpt-small", "local:latest"]);
  const [claude, large, small, local] = options();
  expect(claude.textContent).toBe("claude-x도구추론200K");
  expect(large.textContent).toBe("gpt-large1M");
  expect(small.textContent).toBe("gpt-small도구이미지128K");
  expect(local.textContent).toBe("local:latest");
  // 선택된 모델에서 시작하고 그 행으로 스크롤한다.
  expect(small.getAttribute("aria-selected")).toBe("true");
  expect(active()).toBe("개인 · gpt-small");
  expect(scrolled[scrolled.length - 1]).toBe("개인 · gpt-small");
  expect(host.querySelector<HTMLElement>(".model-picker")).toBeTruthy();
});

it("화살표로 이동하며 스크롤하고 Enter로 고른다", async () => {
  await render();
  expect(active()).toBe("업무 · claude-x");
  await key("ArrowUp");
  expect(active()).toBe("local:latest");
  expect(scrolled[scrolled.length - 1]).toBe("local:latest");
  await key("ArrowDown");
  await key("ArrowDown");
  expect(active()).toBe("업무 · gpt-large");
  await key("Enter");
  expect(onSelect).toHaveBeenCalledWith("c");
  expect(host.querySelector('[role="listbox"]')).toBeNull();
});

it("검색어로 걸러 첫 결과를 고르고 결과가 없으면 상태를 표시한다", async () => {
  await render();
  await type("gpt 개인");
  expect(options().map((option) => option.getAttribute("aria-label"))).toEqual(["개인 · gpt-small"]);
  await type("없는 모델");
  expect(options()).toHaveLength(0);
  expect(host.querySelector('[role="status"]')?.textContent).toBe("결과 없음");
  await key("Enter");
  expect(onSelect).not.toHaveBeenCalled();
  await type("large");
  await key("Enter");
  expect(onSelect).toHaveBeenCalledWith("c");
});

it("Esc로 닫고 기준 단추로 포커스를 돌리며 클릭과 모델 설정을 처리한다", async () => {
  await render();
  await key("Escape");
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  expect(document.activeElement?.textContent).toBe("모델");
  await act(async () => { host.querySelector("button")!.click(); });
  await act(async () => { options()[3].click(); });
  expect(onSelect).toHaveBeenCalledWith("local:latest");
  await act(async () => { host.querySelector("button")!.click(); });
  const settings = [...host.querySelectorAll("button")].find((button) => button.textContent === "모델 설정")!;
  await act(async () => { settings.click(); });
  expect(onSettings).toHaveBeenCalledOnce();
  expect(host.querySelector('[role="dialog"]')).toBeNull();
  // 바깥을 누르면 닫는다.
  await act(async () => { host.querySelector("button")!.click(); });
  await act(async () => { document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })); });
  expect(host.querySelector('[role="dialog"]')).toBeNull();
});
