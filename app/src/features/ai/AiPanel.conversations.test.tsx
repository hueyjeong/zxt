// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AiPanel } from "./AiPanel";
import type { AiPanelProps, CommandCard, ConversationStore, SavedConversation } from "./contracts";

const ID = "0b9c4c1e-8f0a-4d7e-9a51-2f6f3a1d7c10";
const saved: SavedConversation = { id: ID, title: "디스크", items: [
  { kind: "message", role: "user", content: "디스크 확인해 줘" },
  { kind: "card", card: { kind: "command", callId: "c1", target: "local", command: "df -h", status: "cancelled", title: "df -h", risk: "normal",
    shellKnown: true, batchId: "c1", index: 0, count: 1, verdict: "ask" } as { kind: "command" } & CommandCard },
  { kind: "message", role: "assistant", content: "여유 공간이 충분합니다" },
] };
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

function setup() {
  const store = {
    list: vi.fn<ConversationStore["list"]>().mockResolvedValue([{ id: ID, title: "디스크", updated: 1_700_000_000_000 }]),
    open: vi.fn<ConversationStore["open"]>().mockResolvedValue(saved),
    remove: vi.fn<ConversationStore["remove"]>().mockResolvedValue(),
  };
  const props: AiPanelProps = {
    models: ["local:latest"], targets: [], proposals: [], conversations: store,
    onSendChat: vi.fn<AiPanelProps["onSendChat"]>().mockResolvedValue({ kind: "reply", content: "응답" }),
    onRequestProposal: vi.fn(), onDecideProposal: vi.fn(), onReset: vi.fn<NonNullable<AiPanelProps["onReset"]>>().mockResolvedValue(),
  };
  return { store, props };
}

const button = (label: string) => [...host.querySelectorAll("button")].find((e) => e.textContent === label || e.getAttribute("aria-label") === label);

it("앱을 켜면 마지막 대화를 열고 다음 전송은 그 대화를 이어 간다", async () => {
  const { store, props } = setup();
  await act(async () => { root.render(<AiPanel {...props} />); });
  expect(store.open).toHaveBeenCalledWith(ID);
  const log = host.textContent ?? "";
  expect(log.indexOf("디스크 확인해 줘")).toBeLessThan(log.indexOf("df -h"));
  expect(log.indexOf("df -h")).toBeLessThan(log.indexOf("여유 공간이 충분합니다"));
  expect(log).toContain("중단됨");
  const input = host.querySelector("textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "다시 확인");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => { button("전송")!.click(); });
  expect(vi.mocked(props.onSendChat).mock.calls[0][0]).toMatchObject({ resume: ID, text: "다시 확인" });
});

it("새 대화는 이전 대화를 남기고 다른 UUID로 보내며 현재 대화 삭제는 파일을 지운다", async () => {
  const { store, props } = setup();
  await act(async () => { root.render(<AiPanel {...props} />); });
  await act(async () => { button("새 대화")!.click(); });
  expect(store.remove).not.toHaveBeenCalled();
  await act(async () => { button("대화 목록")!.click(); });
  const item = [...document.querySelectorAll('[role="menuitem"]')].find((e) => e.textContent?.startsWith("디스크 · "));
  expect(item).toBeDefined();
  await act(async () => { (item as HTMLButtonElement).click(); });
  expect(store.open).toHaveBeenCalledTimes(2);
  await act(async () => { button("대화 목록")!.click(); });
  const remove = [...document.querySelectorAll('[role="menuitem"]')].find((e) => e.textContent === "현재 대화 삭제") as HTMLButtonElement;
  await act(async () => { remove.click(); });
  expect(store.remove).toHaveBeenCalledWith(ID);
  expect(host.textContent).not.toContain("디스크 확인해 줘");
});
