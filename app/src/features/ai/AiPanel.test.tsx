// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AiPanel } from "./AiPanel";
import type { AgentEvent, AiPanelProps, ChatReply, ExecutionStatus, Proposal } from "./contracts";

const alpha = { targetId: "a", generation: "1", label: "개발" };
const beta = { targetId: "b", generation: "1", label: "개발" };
const card = {
  kind: "reviewable", id: "p1", target: { targetId: "a", generation: "1" },
  node: "dev-01\u001b", displayCommand: "uptime", interpretation: "선택한 노드의 가동 시간과 부하를 조회합니다",
} satisfies Proposal;
let host: HTMLDivElement;
let root: Root;

function setup() {
  return {
    models: ["local:latest"], targets: [alpha, beta], proposals: [] as Proposal[],
    onSendChat: vi.fn<AiPanelProps["onSendChat"]>().mockResolvedValue({ kind: "reply", content: "응답" }),
    onRequestProposal: vi.fn<AiPanelProps["onRequestProposal"]>().mockResolvedValue(card),
    onDecideProposal: vi.fn<AiPanelProps["onDecideProposal"]>().mockImplementation(async ({ decision }) =>
      ({ approve: "approved", reject: "rejected", cancel: "cancelled" })[decision] as "approved" | "rejected" | "cancelled"),
  };
}

async function render(props: AiPanelProps) {
  await act(async () => { root.render(<><textarea aria-label="터미널 입력" /><AiPanel {...props} /></>); });
}

function button(label: string) {
  return [...host.querySelectorAll("button")].find((element) =>
    element.textContent === label || element.getAttribute("aria-label") === label);
}

async function click(label: string) {
  const element = button(label);
  expect(element, label).toBeDefined();
  await act(async () => { element!.click(); });
}

const chip = (label: string) => [...host.querySelectorAll<HTMLButtonElement>('button[aria-haspopup]')]
  .find((element) => element.getAttribute("aria-label")?.startsWith(`${label}: `));

async function select(label: string, option: string) {
  const trigger = chip(label);
  expect(trigger, label).toBeDefined();
  await act(async () => { trigger!.click(); });
  // 모델은 선택 팝오버의 옵션(접근성 이름)으로, 나머지는 메뉴 항목으로 고른다.
  const item = [...host.querySelectorAll<HTMLElement>('[role="menuitem"], [role="option"]')].find((element) =>
    (element.getAttribute("role") === "option" ? element.getAttribute("aria-label") : element.textContent) === option);
  expect(item, option).toBeDefined();
  await act(async () => { item!.click(); });
  expect(host.querySelector('[role="menu"], [role="listbox"]')).toBeNull();
}

const fields = (article: Element | null | undefined) =>
  [...article?.querySelectorAll("[data-field]") ?? []].map((element) => element.textContent);

const input = () => host.querySelector<HTMLTextAreaElement>('textarea[aria-label="메시지 입력"]')!;
const turn = (text: string) => [{ model: "local:latest", providerId: null, conversationId: expect.any(Number), requestId: expect.any(Number), text }, expect.any(Function)];
async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input(), value);
    input().dispatchEvent(new InputEvent("input", { bubbles: true }));
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  host.remove();
  vi.unstubAllGlobals();
});

describe("일반 대화", () => {
  it("선택한 모델에 대화만 보내고 응답의 HTML과 명령을 텍스트로 표시한다", async () => {
    const props = setup();
    const reply = '<img src="invalid"><code>uptime</code> {"operation":"uptime"}';
    props.onSendChat.mockResolvedValueOnce({ kind: "reply", content: reply });
    await render(props);
    await select("조회 대상", "개발 (a)");
    await type("echo CHAT_ONLY");
    // 사용자가 고르기 전에는 첫 모델을 쓴다.
    expect(chip("모델")?.textContent).toBe("local:latest");
    await click("전송");
    expect(document.activeElement).toBe(input());
    expect(host.querySelector('[role="log"]')?.textContent).toContain(reply);
    expect(host.querySelector("img, article")).toBeNull();
    await type("무슨 말을 했지?");
    await click("전송");
    expect(props.onSendChat.mock.calls).toEqual([turn("echo CHAT_ONLY"), turn("무슨 말을 했지?")]);
    const [[first], [next]] = props.onSendChat.mock.calls;
    expect(first.conversationId).toBe(next.conversationId);
    expect(first.requestId).not.toBe(next.requestId);
    expect(props.onRequestProposal).not.toHaveBeenCalled();
    expect(props.onDecideProposal).not.toHaveBeenCalled();
    expect(host.querySelector("textarea")?.value).toBe("");
  });

  it("실패한 전송은 초안을 유지하고 늦은 오류는 사용자가 옮긴 포커스를 뺏지 않는다", async () => {
    const props = setup();
    const reply = Promise.withResolvers<ChatReply>();
    props.onSendChat.mockReturnValueOnce(reply.promise);
    await render(props);
    await select("모델", "local:latest");
    await type("다시 보낼 문장");
    await click("전송");
    const terminal = host.querySelector("textarea")!;
    terminal.focus();
    await act(async () => { reply.resolve({ kind: "error", message: "로컬 모델 연결 오류" }); });
    expect(document.activeElement).toBe(terminal);
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("전송 실패: 로컬 모델 연결 오류");
    expect(input().value).toBe("다시 보낼 문장");
    await click("전송");
    expect(props.onSendChat.mock.calls[1]).toEqual(turn("다시 보낼 문장"));
  });

  it("요청 크기 오류가 나면 기존 대화와 초안을 유지한다", async () => {
    const props = setup();
    await render(props);
    await select("모델", "local:latest");
    await type("첫 질문");
    await click("전송");
    const message = "Ollama 요청 크기 한도를 초과했습니다. 전송되지 않았습니다.";
    props.onSendChat.mockResolvedValueOnce({ kind: "error", message });
    const oversized = "한".repeat(11_000);
    await type(oversized);
    await click("전송");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(`전송 실패: ${message}`);
    expect(host.querySelector('[role="log"]')?.textContent).toBe("나첫 질문AI응답");
    expect(input().value).toBe(oversized);
    expect(props.onRequestProposal).not.toHaveBeenCalled();
    expect(props.onDecideProposal).not.toHaveBeenCalled();
  });
});

it("화면은 전송할 때 한 번만 읽고 첨부를 끈 초안은 다시 켜지지 않는다", async () => {
  const props = setup();
  const screen = { tab: "셸", kind: "terminal", text: "첫 줄\n둘째 줄" };
  const readScreen = vi.fn(() => screen);
  await render({ ...props, readScreen });
  await type("여기서 설정하는 법 알려 줘");
  expect(button("화면 첨부")?.getAttribute("aria-pressed")).toBe("false");
  await type("화면 설명");
  await click("화면 첨부");
  await type("화면에 보이는 이 오류");
  await click("전송");
  expect(props.onSendChat.mock.calls[0][0]).not.toHaveProperty("screen");
  await type("이 로그 설명");
  expect(button("화면 첨부")?.getAttribute("aria-pressed")).toBe("true");
  expect(readScreen).not.toHaveBeenCalled();
  await click("전송");
  expect(readScreen).toHaveBeenCalledTimes(1);
  expect(props.onSendChat.mock.calls[1][0].screen).toEqual(screen);
  expect(host.querySelector("details summary")?.textContent).toBe("화면 참조 · 셸 · 2줄");
});

it("직접 켠 첨부는 실패한 초안에서 유지하고 사용자가 초안을 비우면 해제한다", async () => {
  const props = setup();
  props.onSendChat.mockResolvedValueOnce({ kind: "error", message: "오프라인" });
  const readScreen = vi.fn(() => ({ tab: "셸", kind: "terminal", text: "실패" }));
  await render({ ...props, readScreen });
  await type("설명해 줘"); await click("화면 첨부"); await click("전송");
  expect(input().value).toBe("설명해 줘");
  expect(button("화면 첨부")?.getAttribute("aria-pressed")).toBe("true");
  await type(""); await type("새 질문"); await click("전송");
  expect(readScreen).toHaveBeenCalledTimes(1);
  expect(props.onSendChat.mock.calls[1][0]).not.toHaveProperty("screen");
});

it("외부 모델 대화는 텍스트만 표시하고 사용량 링에서 확인한 뒤 압축한다", async () => {
  const props = setup();
  const end = Promise.withResolvers<void>();
  const onCompact = vi.fn<NonNullable<AiPanelProps["onCompact"]>>().mockReturnValue(end.promise);
  const onCancel = vi.fn().mockResolvedValue(undefined);
  props.onSendChat.mockImplementation(async (_, event) => {
    event({ kind: "usage", used: 7000, window: 8192 });
    return { kind: "reply", content: "uptime" };
  });
  await render({ ...props, models: [...props.models, "foreign"], modelOptions: new Map([["foreign", { label: "OpenAI · GPT", model: "gpt", providerId: "oa", ollama: false, contextWindow: 8192 }]]), onCompact, onCancel });
  await select("조회 대상", "개발 (a)");
  await select("모델", "OpenAI · GPT");
  expect(button("가동 시간 확인")).toBeUndefined();
  await type("질문"); await click("전송");
  expect(props.onSendChat.mock.calls[0][0]).toMatchObject({ model: "gpt", providerId: "oa" });
  expect(button("컨텍스트 85%")?.title).toBe("6.8K/8K");
  await click("컨텍스트 85%"); await click("취소");
  expect(onCompact).not.toHaveBeenCalled();
  await click("컨텍스트 85%");
  await type("다음 질문"); await click("전송");
  expect(button("확인")).toBeUndefined();
  expect(onCompact).not.toHaveBeenCalled();
  await click("컨텍스트 85%"); await click("확인");
  expect(button("컨텍스트 85%")?.disabled).toBe(true);
  expect(input().readOnly).toBe(true);
  await click("대화 요청 취소");
  const [[request, event]] = onCompact.mock.calls;
  expect(onCancel).toHaveBeenCalledWith(request.conversationId, request.requestId);
  await act(async () => { event({ kind: "compacted", before: 7000, after: 999 }); end.resolve(); });
  expect(button("컨텍스트 12%")?.title).toBe("999/8K");
});

it("스킬 도구 호출을 이름과 경로만으로 질문과 답 사이에 한 줄씩 표시한다", async () => {
  const props = setup();
  props.onSendChat.mockImplementation(async (_, event) => {
    event({ kind: "skillRead", name: "deploy", path: null });
    event({ kind: "skillRead", name: "deploy", path: "scripts/run.sh" });
    return { kind: "reply", content: "배포했습니다" };
  });
  await render(props);
  await type("배포해 줘"); await click("전송");
  const log = host.querySelector<HTMLElement>("[role=log]")!;
  expect([...log.querySelectorAll(".a01-msg-body, .a01-skill")].map((line) => line.textContent))
    .toEqual(["배포해 줘", "스킬 읽음: deploy", "스킬 읽음: deploy/scripts/run.sh", "배포했습니다"]);
  await click("새 대화");
  expect(host.querySelector(".a01-skill")).toBeNull();
});

it("채팅과 제안 카드를 하나의 대화 기록에 시간 순서로 표시하고 대상 전환 중에도 초안을 유지한다", async () => {
  const props = setup();
  await render(props);
  const chat = host.querySelector<HTMLElement>(".workspace-chat")!;
  expect(chat.querySelector("h2")?.textContent).toBe("AI");
  expect(chat.getAttribute("aria-labelledby")).toBe(chat.querySelector("h2")?.id);
  expect(host.querySelector('[role="tablist"]')).toBeNull();
  expect(host.querySelector(".a01-empty")?.textContent).toBe("");
  expect(button("가동 시간 확인")).toBeUndefined();
  expect(chip("조회 대상")?.textContent).toBe("대상 선택");
  expect(chip("모델")?.textContent).toBe("local:latest");

  await select("모델", "local:latest");
  await select("조회 대상", "개발 (a)");
  expect(chip("조회 대상")?.getAttribute("aria-label")).toBe("조회 대상: 개발 (a)");
  await type("첫 질문");
  await click("전송");
  await click("가동 시간 확인");
  await type("두 번째 질문");
  await click("전송");
  const roles = () => [...host.querySelector('[role="log"]')!.children]
    .map((element) => element.tagName === "ARTICLE" ? "카드" : element.getAttribute("data-role"));
  expect(roles()).toEqual(["user", "assistant", "카드", "user", "assistant"]);
  expect(host.querySelector(".a01-empty")).toBeNull();
  expect(fields(host.querySelector("article"))).toEqual(["uptime", "dev-01\\u{1b}", card.interpretation]);

  await type("보존할 초안");
  const draft = input();
  await select("조회 대상", "개발 (b)");
  expect(input()).toBe(draft);
  expect(draft.value).toBe("보존할 초안");
  expect(roles()).toEqual(["user", "assistant", "user", "assistant"]);
  await select("조회 대상", "개발 (a)");
  expect(roles()).toEqual(["user", "assistant", "user", "assistant"]);
  expect(draft.value).toBe("보존할 초안");
  expect(props.onRequestProposal).toHaveBeenCalledTimes(1);
  expect(props.onDecideProposal).not.toHaveBeenCalled();
});

it("새 대화는 대화 기록만 비우고 초안과 제안 카드는 유지한다", async () => {
  const props = setup();
  await render({ ...props, proposals: [card] });
  expect(button("새 대화")?.disabled).toBe(true);
  await select("모델", "local:latest");
  await select("조회 대상", "개발 (a)");
  await type("질문");
  await click("전송");
  await type("남길 초안");
  expect(button("새 대화")?.disabled).toBe(false);
  await click("새 대화");
  expect(host.querySelectorAll(".a01-msg")).toHaveLength(0);
  expect(host.querySelectorAll("article")).toHaveLength(1);
  expect(input().value).toBe("남길 초안");
  expect(document.activeElement).toBe(input());
  await click("전송");
  expect(props.onSendChat.mock.calls[1]).toEqual(turn("남길 초안"));
  expect(props.onSendChat.mock.calls[1][0].conversationId).not.toBe(props.onSendChat.mock.calls[0][0].conversationId);
});

describe("입력 키", () => {
  async function key(init: KeyboardEventInit) {
    const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...init });
    await act(async () => { input().dispatchEvent(event); });
    return event;
  }

  it("Enter로 전송하고 Shift+Enter는 줄바꿈으로 남긴다", async () => {
    const props = setup();
    await render(props);
    await select("모델", "local:latest");
    await type("첫 줄");
    const shifted = await key({ shiftKey: true });
    expect(shifted.defaultPrevented).toBe(false);
    expect(props.onSendChat).not.toHaveBeenCalled();
    const enter = await key({});
    expect(enter.defaultPrevented).toBe(true);
    expect(props.onSendChat.mock.calls).toEqual([turn("첫 줄")]);
    expect(input().value).toBe("");
    expect(host.querySelector('[role="log"]')?.textContent).toBe("나첫 줄AI응답");
  });

  it.each([{ isComposing: true }, { keyCode: 229 }])("IME 조합 중 Enter는 전송하지 않는다 (%o)", async (init) => {
    const props = setup();
    await render(props);
    await select("모델", "local:latest");
    await type("한글 조합");
    const event = await key(init);
    expect(event.defaultPrevented).toBe(false);
    expect(props.onSendChat).not.toHaveBeenCalled();
    expect(input().value).toBe("한글 조합");
  });

  it("모델이 없으면 Enter로 전송하지 않는다", async () => {
    const props = { ...setup(), models: [] };
    await render(props);
    await type("보낼 수 없는 문장");
    await key({});
    expect(props.onSendChat).not.toHaveBeenCalled();
    expect(input().value).toBe("보낼 수 없는 문장");
  });
});

describe("제안 검토", () => {
  it.each(["target", "generation", "removed", "cancel"])("대상 전환·삭제 또는 취소(%s) 후 이전 응답을 버린다", async (change) => {
    const props = setup();
    const pending = Promise.withResolvers<Proposal>();
    props.onRequestProposal.mockReturnValueOnce(pending.promise);
    await render(props);
    await select("모델", "local:latest");
    await select("조회 대상", "개발 (a)");
    await type("채팅 초안");
    await click("가동 시간 확인");
    expect(props.onRequestProposal.mock.calls[0][0]).toEqual({
      model: "local:latest", target: { targetId: "a", generation: "1" }, operation: "uptime",
    });
    await render({ ...props, targets: [{ ...alpha }, beta] });
    expect(props.onRequestProposal.mock.calls[0][1].aborted).toBe(false);
    expect(host.querySelector(".a01-proposals [role=status]")?.textContent).toBe("제안 요청 중");
    if (change === "target") {
      await select("조회 대상", "개발 (b)");
      await select("조회 대상", "개발 (a)");
    } else if (change === "generation") {
      await render({ ...props, targets: [{ ...alpha, generation: "2" }, beta] });
      await select("조회 대상", "개발 (a)");
    } else if (change === "removed") {
      await render({ ...props, targets: [beta] });
    } else {
      await click("요청 취소");
    }
    expect(props.onRequestProposal.mock.calls[0][1].aborted).toBe(true);
    expect(button("요청 취소")).toBeUndefined();
    if (change === "removed") await render(props);
    await act(async () => { pending.resolve(card); });
    expect(host.querySelector("article")).toBeNull();
    expect(host.querySelector(".a01-proposals [role=alert]")).toBeNull();
    expect(input().value).toBe("채팅 초안");
    expect(props.onSendChat).not.toHaveBeenCalled();
    expect(props.onDecideProposal).not.toHaveBeenCalled();
  });

  it("같은 표시명의 다른 대상이 응답하면 오류로 표시한다", async () => {
    const props = setup();
    props.onRequestProposal.mockResolvedValueOnce({ ...card, target: beta });
    await render(props);
    await select("모델", "local:latest");
    await select("조회 대상", "개발 (a)");
    await click("가동 시간 확인");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("제안 요청 실패");
    expect(button("승인")).toBeUndefined();
  });

  it("조회 카드의 대상·명령·해석을 표시하고 중복 승인을 한 번만 기록한다", async () => {
    const props = setup();
    await render({ ...props, proposals: [card, card] });
    await select("조회 대상", "개발 (a)");
    const [article] = host.querySelectorAll("article");
    expect(fields(article)).toEqual(["uptime", "dev-01\\u{1b}", card.interpretation]);
    expect(host.querySelectorAll("article")).toHaveLength(1);
    const approval = button("승인")!;
    await act(async () => { approval.click(); approval.click(); });
    expect(props.onDecideProposal.mock.calls).toEqual([[{ proposalId: "p1", decision: "approve" }]]);
    expect(article.querySelector("[role=status]")?.textContent).toBe("승인됨");
    expect(props.onSendChat).not.toHaveBeenCalled();
    expect(props.onRequestProposal).not.toHaveBeenCalled();
  });

  it.each(["reviewable", "blocked", "unregistered"] as const)("%s 카드의 취소를 기록하고 재승인을 막는다", async (kind) => {
    const props = setup();
    await render({ ...props, proposals: [{ ...card, kind }] });
    await select("조회 대상", "개발 (a)");
    if (kind !== "reviewable") {
      expect(button("승인")).toBeUndefined();
      expect(host.querySelector("article code")).toBeNull();
      expect(host.querySelector("article")?.textContent).toContain(kind === "blocked" ? "차단된 조회" : "미등록 조회");
    }
    await click("취소");
    expect(props.onDecideProposal.mock.calls).toEqual([[{ proposalId: "p1", decision: "cancel" }]]);
    expect(host.querySelector("article [role=status]")?.textContent).toBe("취소됨");
    expect(button("승인")).toBeUndefined();
    expect(button("취소")).toBeUndefined();
  });

  it("검토 중 대상을 바꾸면 이전 결정 응답을 다른 카드에 적용하지 않는다", async () => {
    const props = setup();
    const decision = Promise.withResolvers<"approved">();
    props.onDecideProposal.mockReturnValueOnce(decision.promise);
    const second = { ...card, id: "p2", node: "dev-02", target: beta };
    await render({ ...props, proposals: [card, second] });
    await select("조회 대상", "개발 (a)");
    await click("승인");
    await select("조회 대상", "개발 (b)");
    await act(async () => { decision.resolve("approved"); });
    expect(host.querySelector("article [data-field=node]")?.textContent).toBe("dev-02");
    expect(host.querySelector("article [role=status]")).toBeNull();
    await select("조회 대상", "개발 (a)");
    expect(host.querySelector("article [role=status]")?.textContent).toBe("검토 종료");
    expect(button("승인")).toBeUndefined();
  });

  it("같은 노드 ID라도 실제 SSM 프로필과 리전을 구분해 표시한다", async () => {
    const first = { ...card, ssm: { profile: "ops-a", region: "ap-northeast-2" } };
    const second = {
      ...card, kind: "blocked" as const, id: "p2", target: beta,
      ssm: { profile: "ops-b", region: "us-west-2" }
    };
    await render({ ...setup(), proposals: [first, second] });
    const values = () => fields(host.querySelector("article"));
    await select("조회 대상", "개발 (a)");
    expect(values()).toEqual(["uptime", "dev-01\\u{1b}", "ops-a", "ap-northeast-2", card.interpretation]);
    await select("조회 대상", "개발 (b)");
    expect(values()).toEqual(["dev-01\\u{1b}", "ops-b", "us-west-2"]);
  });

  it.each([false, true])("결정 활성화 후 포커스를 이어 받고 다른 탭 입력은 유지한다 (%s)", async (move) => {
    const props = setup();
    const response = Promise.withResolvers<"rejected">();
    props.onDecideProposal.mockReturnValueOnce(response.promise);
    await render({ ...props, proposals: [card] });
    await select("조회 대상", "개발 (a)");
    button("승인")!.focus();
    await click("승인");
    const status = host.querySelector("article [role=status]");
    expect(status?.textContent).toBe("기록 중");
    expect(document.activeElement).toBe(status);
    const terminal = host.querySelector("textarea")!;
    if (move) terminal.focus();
    await act(async () => { response.resolve("rejected"); });
    expect(status?.textContent).toBe("거절됨");
    expect(document.activeElement).toBe(move ? terminal : status);
  });
});

describe("승인된 작업 실행", () => {
  const history = [{ proposal: card, decision: "approved" as const }];

  it("승인된 카드에 대상·절대 경로·인자·정책을 표시하고 중지와 종료 상태를 구분한다", async () => {
    const props = setup();
    const execute = vi.fn<NonNullable<AiPanelProps["onExecuteProposal"]>>().mockImplementation(async () => {});
    const stop = vi.fn<NonNullable<AiPanelProps["onStopExecution"]>>().mockImplementation(async () => {});
    await render({ ...props, history, onExecuteProposal: execute, onStopExecution: stop });
    await select("조회 대상", "개발 (a)");
    expect(button("실행")).toBeDefined();
    await click("실행");
    expect(execute.mock.calls).toEqual([["p1", "uptime"]]);

    const status: ExecutionStatus = {
      proposalId: "p1", approvalId: "3", jobId: "3", taskId: "uptime", sessionId: "7", selectionId: "2",
      node: "dev-01", account: "zxt-ai-control", program: "/usr/bin/uptime", args: [], policy: "allowed",
      phase: "running", output: " 10:32 up 2 days\n",
    };
    const rerender = async (next: ExecutionStatus) => act(async () => {
      root.render(<><textarea aria-label="터미널 입력" /><AiPanel {...props} history={history}
        execution={next} onExecuteProposal={execute} onStopExecution={stop} /></>);
    });
    await rerender(status);
    const panel = host.querySelector(".a01-execution");
    expect(panel?.textContent).toContain("dev-01");
    expect(panel?.textContent).toContain("/usr/bin/uptime");
    expect(panel?.textContent).toContain("(없음)");
    expect(panel?.textContent).toContain("허용된 조회 작업");
    expect(panel?.textContent).toContain("실행 중");
    expect(panel?.textContent).toContain("10:32 up 2 days");
    await click("중지");
    expect(stop.mock.calls).toEqual([["3"]]);

    await rerender({ ...status, phase: "unconfirmed", error: "제어 채널이 끊겼습니다" });
    expect(host.querySelector(".a01-execution")?.textContent).toContain("종료 확인 불가");
    await rerender({ ...status, phase: "exited", code: 0 });
    expect(host.querySelector(".a01-execution")?.textContent).toContain("종료됨");
  });
});

describe("우클릭 메뉴", () => {
  let clipboard: { writeText: ReturnType<typeof vi.fn>; readText: ReturnType<typeof vi.fn> };
  beforeEach(() => {
    clipboard = { writeText: vi.fn().mockResolvedValue(undefined), readText: vi.fn().mockResolvedValue("붙임") };
    Object.defineProperty(navigator, "clipboard", { value: clipboard, configurable: true });
  });
  afterEach(() => { Reflect.deleteProperty(navigator, "clipboard"); });

  async function contextMenu(element: Element, init: MouseEventInit = {}) {
    const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 20, ...init });
    await act(async () => { element.dispatchEvent(event); });
    return event;
  }
  async function keyMenu(element: Element, init: KeyboardEventInit) {
    const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
    await act(async () => { element.dispatchEvent(event); });
    return event;
  }
  async function escape() {
    await act(async () => { menu()!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(menu()).toBeNull();
  }
  const menu = () => host.querySelector('[role="menu"]');
  const menuItems = () => [...host.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];
  const items = () => menuItems().map((item) => item.textContent);
  async function choose(label: string) {
    const item = menuItems().find((element) => element.textContent === label);
    expect(item, label).toBeDefined();
    await act(async () => { item!.click(); });
    expect(menu()).toBeNull();
  }
  async function chat(props: ReturnType<typeof setup>, text: string) {
    await type(text);
    await click("전송");
    expect(props.onSendChat).toHaveBeenCalled();
  }

  it("메시지 메뉴로 전체와 선택 영역을 복사하고 입력창 커서 위치에 넣는다", async () => {
    const props = setup();
    await render(props);
    await chat(props, "echo 질문");
    const [user, assistant] = [...host.querySelectorAll<HTMLElement>(".a01-msg")];

    expect((await contextMenu(user)).defaultPrevented).toBe(true);
    expect(menu()?.getAttribute("aria-label")).toBe("내 메시지 메뉴");
    expect(items()).toEqual(["복사", "입력창에 넣기"]);
    await choose("복사");
    expect(clipboard.writeText.mock.calls).toEqual([["echo 질문"]]);

    await contextMenu(assistant);
    expect(menu()?.getAttribute("aria-label")).toBe("AI 메시지 메뉴");
    expect(items()).toEqual(["복사"]);
    await choose("복사");
    expect(clipboard.writeText.mock.calls[1]).toEqual(["응답"]);

    const body = user.querySelector("p")!.firstChild!;
    document.getSelection()!.setBaseAndExtent(body, 0, body, 4);
    await contextMenu(user);
    expect(items()).toEqual(["복사", "선택 영역 복사", "입력창에 넣기"]);
    await choose("선택 영역 복사");
    expect(clipboard.writeText.mock.calls[2]).toEqual(["echo"]);
    await contextMenu(assistant);
    expect(items()).toEqual(["복사"]);
    await escape();
    document.getSelection()!.removeAllRanges();

    await type("앞뒤");
    input().setSelectionRange(1, 1);
    await contextMenu(user);
    await choose("입력창에 넣기");
    expect(input().value).toBe("앞echo 질문뒤");
    expect(document.activeElement).toBe(input());
    expect(input().selectionStart).toBe("앞echo 질문".length);
  });

  it("제안 카드 메뉴는 켜진 동작만 넣고 승인과 실행은 넣지 않는다", async () => {
    const props = setup();
    const ssmCard = { ...card, ssm: { profile: "dev", region: "ap-northeast-2" } } satisfies Proposal;
    await render({ ...props, proposals: [ssmCard] });
    await select("조회 대상", "개발 (a)");
    const article = host.querySelector("article")!;
    await contextMenu(article);
    expect(menu()?.getAttribute("aria-label")).toBe("조회 제안 메뉴");
    expect(items()).toEqual(["명령 복사", "대상 복사", "거절", "취소"]);
    await choose("명령 복사");
    await contextMenu(article.querySelector('[data-field="node"]')!);
    expect(host.querySelectorAll('[role="menu"]')).toHaveLength(1);
    await choose("대상 복사");
    expect(clipboard.writeText.mock.calls).toEqual([["uptime"], ["dev-01\\u{1b} / dev / ap-northeast-2"]]);

    await contextMenu(article);
    await choose("거절");
    expect(props.onDecideProposal.mock.calls).toEqual([[{ proposalId: "p1", decision: "reject" }]]);
    expect(host.querySelector(".a01-badge")?.textContent).toBe("거절됨");
    expect(document.activeElement).toBe(host.querySelector(".a01-badge"));
    await contextMenu(article);
    expect(items()).toEqual(["명령 복사", "대상 복사"]);
  });

  it("승인된 카드 메뉴에 실행이 없고 차단 카드에는 명령 복사가 없다", async () => {
    const props = setup();
    const blocked = { kind: "blocked", id: "p2", target: card.target, node: "dev-02" } satisfies Proposal;
    await render({ ...props, proposals: [blocked], history: [{ proposal: card, decision: "approved" }],
      onExecuteProposal: vi.fn<NonNullable<AiPanelProps["onExecuteProposal"]>>().mockResolvedValue(undefined) });
    await select("조회 대상", "개발 (a)");
    const articles = [...host.querySelectorAll("article")];
    const approved = articles.find((article) => article.dataset.kind === "reviewable")!;
    const other = articles.find((article) => article.dataset.kind === "blocked")!;
    expect(button("실행")).toBeDefined();
    await contextMenu(approved);
    expect(items()).toEqual(["명령 복사", "대상 복사"]);
    await contextMenu(other);
    expect(items()).toEqual(["대상 복사", "거절", "취소"]);
    expect(items()).not.toContain("승인");
  });

  it("실행 결과 메뉴는 출력을 복사하고 실행 중에는 승인 ID로 중지한다", async () => {
    const props = setup();
    const stop = vi.fn<NonNullable<AiPanelProps["onStopExecution"]>>().mockResolvedValue(undefined);
    const status: ExecutionStatus = { proposalId: "p1", approvalId: "3", phase: "running", output: " 10:32 up 2 days\n\u0007" };
    const view = (execution: ExecutionStatus) => render({ ...props, history: [{ proposal: card, decision: "approved" }],
      execution, onStopExecution: stop });
    await view(status);
    await select("조회 대상", "개발 (a)");
    const panel = host.querySelector(".a01-execution")!;
    await contextMenu(panel.querySelector("pre")!);
    expect(menu()?.getAttribute("aria-label")).toBe("실행 상태 메뉴");
    expect(items()).toEqual(["출력 복사", "중지"]);
    await choose("출력 복사");
    expect(clipboard.writeText.mock.calls).toEqual([[" 10:32 up 2 days\n\\u{7}"]]);
    await contextMenu(panel);
    await choose("중지");
    expect(stop.mock.calls).toEqual([["3"]]);

    await view({ ...status, phase: "exited", code: 0 });
    await contextMenu(host.querySelector(".a01-execution")!);
    expect(items()).toEqual(["출력 복사"]);
  });

  it("대화 기록 빈 공간 메뉴로 대화를 복사하고 새 대화를 시작한다", async () => {
    const props = setup();
    await render(props);
    await contextMenu(host.querySelector(".a01-scroll")!);
    expect(menu()?.getAttribute("aria-label")).toBe("대화 기록 메뉴");
    expect(items()).toEqual(["대화 복사", "새 대화"]);
    expect(menuItems().every((item) => item.disabled)).toBe(true);
    await escape();

    await chat(props, "질문");
    await contextMenu(host.querySelector(".a01-log")!);
    await choose("대화 복사");
    expect(clipboard.writeText.mock.calls).toEqual([["나: 질문\n\nAI: 응답"]]);
    await contextMenu(host.querySelector(".a01-log")!);
    await choose("새 대화");
    expect(host.querySelectorAll(".a01-msg")).toHaveLength(0);
    expect(document.activeElement).toBe(input());
  });

  it("입력창 메뉴는 기본 편집 메뉴를 막고 커서 위치에 붙여넣는다", async () => {
    const props = setup();
    await render(props);
    await type("가나다");
    input().focus();
    input().setSelectionRange(1, 2);
    const event = await contextMenu(input());
    expect(event.defaultPrevented).toBe(true);
    expect(menu()?.getAttribute("aria-label")).toBe("입력 메뉴");
    expect(items()).toEqual(["잘라내기", "복사", "붙여넣기", "모두 선택", "보내기"]);
    await choose("복사");
    expect(clipboard.writeText.mock.calls).toEqual([["나"]]);
    expect(document.activeElement).toBe(input());

    await contextMenu(input());
    await choose("붙여넣기");
    expect(clipboard.readText).toHaveBeenCalledTimes(1);
    expect(input().value).toBe("가붙임다");
    expect(input().selectionStart).toBe(3);

    input().setSelectionRange(0, 1);
    await contextMenu(input());
    await choose("잘라내기");
    expect(clipboard.writeText.mock.calls[1]).toEqual(["가"]);
    expect(input().value).toBe("붙임다");

    await contextMenu(input());
    await choose("모두 선택");
    expect([input().selectionStart, input().selectionEnd]).toEqual([0, 3]);
    await contextMenu(input());
    await choose("보내기");
    expect(props.onSendChat.mock.calls).toEqual([turn("붙임다")]);

    await contextMenu(input());
    expect(items()).toEqual(["잘라내기", "복사", "붙여넣기", "모두 선택"]);
    expect(menuItems().filter((item) => !item.disabled).map((item) => item.textContent)).toEqual(["붙여넣기"]);
  });

  it("Shift 우클릭은 기본 메뉴로 남긴다", async () => {
    await render(setup());
    expect((await contextMenu(input(), { shiftKey: true })).defaultPrevented).toBe(false);
    expect((await contextMenu(host.querySelector(".a01-scroll")!, { shiftKey: true })).defaultPrevented).toBe(false);
    expect(menu()).toBeNull();
  });

  it("메뉴 키와 Shift+F10으로 열고 닫으면 원래 요소로 포커스를 돌린다", async () => {
    await render(setup());
    input().focus();
    const event = await keyMenu(input(), { key: "ContextMenu" });
    expect(event.defaultPrevented).toBe(true);
    expect(items()).toEqual(["잘라내기", "복사", "붙여넣기", "모두 선택"]);
    expect(document.activeElement?.textContent).toBe("붙여넣기");
    await escape();
    expect(document.activeElement).toBe(input());

    expect((await keyMenu(input(), { key: "F10" })).defaultPrevented).toBe(false);
    expect(menu()).toBeNull();

    const targetChip = chip("조회 대상")!;
    targetChip.focus();
    await keyMenu(targetChip, { key: "F10", shiftKey: true });
    expect(menu()?.getAttribute("aria-label")).toBe("조회 대상");
    expect(items()).toEqual(["개발 (a)", "개발 (b)"]);
    await escape();
    expect(document.activeElement).toBe(targetChip);
  });

  it("조회 대상 칩을 우클릭하면 대상 목록을 포인터 위치에 띄운다", async () => {
    await render(setup());
    await select("조회 대상", "개발 (a)");
    await contextMenu(chip("조회 대상")!, { clientX: 30, clientY: 40 });
    expect(items()).toEqual(["개발 (a)", "개발 (b)", "대상 선택 해제"]);
    const opened = menu() as HTMLElement;
    expect([opened.style.left, opened.style.top]).toEqual(["30px", "40px"]);
    await choose("개발 (b)");
    expect(chip("조회 대상")?.getAttribute("aria-label")).toBe("조회 대상: 개발 (b)");
  });

  it("붙여넣기와 잘라내기 뒤 같은 값으로 다시 입력해도 초안이 화면과 맞는다", async () => {
    const props = setup();
    await render(props);
    await type("abc");
    input().focus();
    input().setSelectionRange(0, 1);
    await contextMenu(input());
    await choose("잘라내기");
    expect(input().value).toBe("bc");
    await type("abc");
    expect(input().value).toBe("abc");
    await click("전송");
    expect(props.onSendChat.mock.calls[0]).toEqual(turn("abc"));

    input().focus();
    await contextMenu(input());
    await choose("붙여넣기");
    expect(input().value).toBe("붙임");
    await type("");
    expect(input().value).toBe("");
    expect(button("전송")?.disabled).toBe(true);
  });

  it("입력창에 넣은 뒤 모두 지우면 초안도 빈다", async () => {
    const props = setup();
    await render(props);
    await chat(props, "질문");
    await contextMenu(host.querySelector('.a01-msg[data-role="user"]')!);
    await choose("입력창에 넣기");
    expect(input().value).toBe("질문");
    expect(button("전송")?.disabled).toBe(false);
    await type("");
    expect(input().value).toBe("");
    expect(button("전송")?.disabled).toBe(true);
  });

  it("늦게 온 붙여넣기 응답은 그사이 입력이 바뀌었으면 버리고 겹친 붙여넣기는 무시한다", async () => {
    await render(setup());
    const late = Promise.withResolvers<string>();
    clipboard.readText.mockReturnValueOnce(late.promise);
    await type("처음");
    input().focus();
    await contextMenu(input());
    await choose("붙여넣기");
    await contextMenu(input());
    await choose("붙여넣기");
    expect(clipboard.readText).toHaveBeenCalledTimes(1);
    await type("바뀐 값");
    await act(async () => { late.resolve("늦은 글자"); });
    expect(input().value).toBe("바뀐 값");

    await contextMenu(input());
    await choose("붙여넣기");
    expect(clipboard.readText).toHaveBeenCalledTimes(2);
    expect(input().value).toBe("바뀐 값붙임");
  });

  it("늦게 온 붙여넣기 응답은 값이 같아도 입력창에 포커스가 없으면 포커스를 옮기지 않고 값만 넣는다", async () => {
    await render(setup());
    const late = Promise.withResolvers<string>();
    clipboard.readText.mockReturnValueOnce(late.promise);
    await type("처음");
    input().focus();
    input().setSelectionRange(2, 2);
    await contextMenu(input());
    await choose("붙여넣기");
    const other = button("전송")!;
    await act(async () => { other.focus(); });
    expect(document.activeElement).toBe(other);
    await act(async () => { late.resolve("늦은 글자"); });
    expect(input().value).toBe("처음늦은 글자");
    expect(document.activeElement).toBe(other);
    await click("전송");
  });

  it("열린 메뉴는 상태가 바뀌면 사라진 동작을 바로 뺀다", async () => {
    const props = setup();
    const stop = vi.fn<NonNullable<AiPanelProps["onStopExecution"]>>().mockResolvedValue(undefined);
    const running: ExecutionStatus = { proposalId: "p1", approvalId: "3", phase: "running", output: "" };
    await render({ ...props, proposals: [card] });
    await select("조회 대상", "개발 (a)");
    await contextMenu(host.querySelector("article")!);
    expect(items()).toEqual(["명령 복사", "대상 복사", "거절", "취소"]);
    await render({ ...props, proposals: [card], history: [{ proposal: card, decision: "rejected" }] });
    expect(items()).toEqual(["명령 복사", "대상 복사"]);
    await escape();

    const approved = { ...props, history: [{ proposal: card, decision: "approved" as const }], onStopExecution: stop };
    await render({ ...approved, execution: running });
    await contextMenu(host.querySelector(".a01-execution")!);
    expect(items()).toEqual(["출력 복사", "중지"]);
    await render({ ...approved, execution: { ...running, phase: "exited", code: 0 } });
    expect(items()).toEqual(["출력 복사"]);
    expect(stop).not.toHaveBeenCalled();
  });

  it("포커스가 있던 메뉴 항목이 상태 변화로 사라지면 남은 켜진 항목으로 포커스를 옮긴다", async () => {
    const props = setup();
    const stop = vi.fn<NonNullable<AiPanelProps["onStopExecution"]>>().mockResolvedValue(undefined);
    const running: ExecutionStatus = { proposalId: "p1", approvalId: "3", phase: "running", output: "" };
    const approved = { ...props, history: [{ proposal: card, decision: "approved" as const }], onStopExecution: stop };
    await render({ ...approved, execution: running });
    await select("조회 대상", "개발 (a)");
    await contextMenu(host.querySelector(".a01-execution")!);
    expect(items()).toEqual(["출력 복사", "중지"]);
    const last = menuItems()[1];
    await act(async () => { last.focus(); });
    expect(document.activeElement).toBe(last);
    await render({ ...approved, execution: { ...running, phase: "exited", code: 0 } });
    expect(items()).toEqual(["출력 복사"]);
    expect(document.activeElement?.textContent).toBe("출력 복사");
    expect(stop).not.toHaveBeenCalled();
  });

  it("켜진 항목이 없는 메뉴도 키보드로 닫고 메뉴 키를 뗄 때 오는 contextmenu로 다시 열지 않는다", async () => {
    await render(setup());
    await select("조회 대상", "개발 (a)");
    const suggestion = button("가동 시간 확인")!;
    suggestion.focus();
    await keyMenu(suggestion, { key: "ContextMenu" });
    expect(menu()?.getAttribute("aria-label")).toBe("대화 기록 메뉴");
    expect(menuItems().every((item) => item.disabled)).toBe(true);
    expect(document.activeElement).toBe(menu());
    const after = await contextMenu(document.activeElement!);
    expect(after.defaultPrevented).toBe(true);
    expect(host.querySelectorAll('[role="menu"]')).toHaveLength(1);
    await escape();
    expect(document.activeElement).toBe(suggestion);
  });

  it("메시지에 포커스를 두고 메뉴 키로 메뉴를 연다", async () => {
    const props = setup();
    await render(props);
    await chat(props, "질문");
    const message = host.querySelector<HTMLElement>('.a01-msg[data-role="assistant"]')!;
    message.focus();
    expect(document.activeElement).toBe(message);
    await keyMenu(message, { key: "F10", shiftKey: true });
    expect(menu()?.getAttribute("aria-label")).toBe("AI 메시지 메뉴");
    await escape();
    expect(document.activeElement).toBe(message);
  });

  it("실행 출력의 선택 영역을 복사한다", async () => {
    const props = setup();
    await render({ ...props, history: [{ proposal: card, decision: "approved" }],
      execution: { proposalId: "p1", phase: "exited", output: "10:32 up 2 days" } });
    await select("조회 대상", "개발 (a)");
    const output = host.querySelector("pre")!.firstChild!;
    document.getSelection()!.setBaseAndExtent(output, 6, output, 15);
    await contextMenu(host.querySelector("pre")!);
    expect(items()).toEqual(["출력 복사", "선택 영역 복사"]);
    await choose("선택 영역 복사");
    expect(clipboard.writeText.mock.calls).toEqual([["up 2 days"]]);
    document.getSelection()!.removeAllRanges();
  });
});

describe("에이전트 명령", () => {
  const pending = { kind: "command", callId: "1", target: "웹 서버", command: "df -h\n", cwd: "/srv", status: "pending", code: null, detail: null, output: null,
    title: "디스크 확인", explanation: null, steps: [{ op: null, text: "df -h", risk: "normal" }], risk: "normal", shellKnown: true,
    batchId: "1", index: 0, count: 1, verdict: "ask", suggestion: null } as const;
  const fold = (article: Element | null, summary: string) =>
    [...article?.querySelectorAll("details") ?? []].find((details) => details.querySelector("summary")?.textContent === summary);

  it("승인 대기 카드는 실행과 거부를 대화 ID와 카드 ID로만 보내고 결과를 접어 둔다", async () => {
    const props = setup();
    const end = Promise.withResolvers<ChatReply>();
    const onDecideCommand = vi.fn<NonNullable<AiPanelProps["onDecideCommand"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => { event(pending); return end.promise; });
    await render({ ...props, onDecideCommand });
    await type("디스크 확인해 줘"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    expect(fields(article)).toEqual(["디스크 확인", "웹 서버", "/srv", "df -h", "df -h\n"]);
    expect(article?.querySelector('[role="status"]')?.textContent).toBe("승인 대기");
    const log = [...host.querySelectorAll(".a01-log > *")];
    expect(log.indexOf(article!)).toBeGreaterThan(log.findIndex((element) => element.textContent === "디스크 확인해 줘"));
    await click("실행");
    const [[conversationId]] = props.onSendChat.mock.calls.map(([request]) => [request.conversationId]);
    expect(onDecideCommand).toHaveBeenCalledWith(conversationId, "1", true);
    expect(button("실행")?.disabled).toBe(true);
    const event = props.onSendChat.mock.calls[0][1];
    await act(async () => { event({ ...pending, status: "exited", code: 0, output: "/dev/sda1 50%" }); end.resolve({ kind: "reply", content: "여유 50%" }); });
    expect(button("실행")).toBeUndefined();
    expect(article?.querySelector('[role="status"]')?.textContent).toBe("종료 코드 0");
    expect(fold(article, "출력")?.open).toBe(false);
    expect(fold(article, "출력")?.querySelector("pre")?.textContent).toBe("/dev/sda1 50%");
  });

  it("거부 실패는 버튼을 다시 켜고 실행 모드는 설정으로만 바꾼다", async () => {
    const props = setup();
    const onDecideCommand = vi.fn<NonNullable<AiPanelProps["onDecideCommand"]>>().mockRejectedValue("승인 대기 중인 명령이 없습니다");
    const end = Promise.withResolvers<ChatReply>();
    props.onSendChat.mockImplementationOnce(async (_, event) => {
      event(pending);
      return end.promise;
    });
    await render({ ...props, onDecideCommand });
    await type("확인"); await click("전송");
    expect(props.onSendChat.mock.calls[0][0]).not.toHaveProperty("autoRun");
    await click("거부");
    expect(onDecideCommand).toHaveBeenCalledWith(expect.any(Number), "1", false);
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("승인 대기 중인 명령이 없습니다");
    expect(button("거부")?.disabled).toBe(false);
    await act(async () => { end.resolve({ kind: "reply", content: "대기" }); });
    expect(chip("실행 모드")).toBeUndefined();
    const onPermissionMode = vi.fn();
    await render({ ...props, onDecideCommand, permissionMode: "readAuto", onPermissionMode });
    expect(chip("실행 모드")?.textContent).toBe("읽기 자동");
    await select("실행 모드", "전체 자동");
    expect(onPermissionMode).toHaveBeenCalledWith("fullAuto");
    await type("다시"); await click("전송");
    expect(props.onSendChat.mock.calls[1][0]).not.toHaveProperty("autoRun");
  });

  it("항상 허용은 제안 패턴과 범위를 보이고 호출 ID와 범위만 보낸다", async () => {
    const props = setup();
    const onAllowAlways = vi.fn<NonNullable<AiPanelProps["onAllowAlways"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => { event({ ...pending, suggestion: "run:df *" }); return new Promise(() => {}); });
    await render({ ...props, onDecideCommand: vi.fn(), onAllowAlways });
    await type("디스크"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    expect(article?.querySelector('[data-field="suggestion"]')?.textContent).toBe("run:df *");
    await click("모든 대상에서 항상 허용");
    expect(onAllowAlways).toHaveBeenCalledWith(expect.any(Number), "1", "all");
    expect(button("이 대상에서 항상 허용")).toBeUndefined();
  });

  it("모두 실행은 위험·분해 불가 항목을 빼고 보낸다", async () => {
    const props = setup();
    const onDecideAll = vi.fn<NonNullable<AiPanelProps["onDecideAll"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => {
      event({ ...pending, count: 3 });
      event({ ...pending, callId: "2", index: 1, count: 3, command: "rm -rf x", risk: "danger", steps: [{ op: null, text: "rm -rf x", risk: "danger" }] });
      event({ ...pending, callId: "3", index: 2, count: 3, command: "a $(b)", risk: "danger", steps: null });
      return new Promise(() => {});
    });
    await render({ ...props, onDecideCommand: vi.fn(), onDecideAll });
    await type("묶음"); await click("전송");
    await click("모두 실행");
    expect(onDecideAll).toHaveBeenCalledWith(expect.any(Number), "1", ["1"], true);
  });

  it("제안 패턴이 없는 카드에는 항상 허용이 없다", async () => {
    const props = setup();
    props.onSendChat.mockImplementation(async (_, event) => { event({ ...pending, command: "python3 x.py" }); return new Promise(() => {}); });
    await render({ ...props, onDecideCommand: vi.fn(), onAllowAlways: vi.fn() });
    await type("실행"); await click("전송");
    expect(button("이 대상에서 항상 허용")).toBeUndefined();
    expect(button("모든 대상에서 항상 허용")).toBeUndefined();
  });

  it("새 턴이 먼저 시작돼도 앞 턴 카드의 마지막 상태를 반영하고 앞 턴의 새 카드는 버린다", async () => {
    const props = setup();
    let first: ((event: AgentEvent) => void) | undefined;
    props.onSendChat.mockImplementationOnce(async (_, event) => { first = event; event({ ...pending, status: "running" }); return { kind: "reply", content: "끝" }; })
      .mockImplementationOnce(async () => new Promise(() => {}));
    await render({ ...props, onDecideCommand: vi.fn() });
    await type("하나"); await click("전송");
    await type("둘"); await click("전송");
    await act(async () => { first!({ ...pending, status: "cancelled" }); first!({ ...pending, callId: "9", status: "pending" }); });
    const articles = host.querySelectorAll('article[aria-label="명령"]');
    expect(articles).toHaveLength(1);
    expect(articles[0].querySelector('[role="status"]')?.textContent).toBe("중단됨");
  });

  it("카드는 제목, 모델 작성 설명, 연산자 단계, 위험 배지를 그리고 원문은 접는다", async () => {
    const props = setup();
    props.onSendChat.mockImplementation(async (_, event) => {
      event({ ...pending, command: "df -h && rm -rf /tmp/x || echo 실패; ls | wc -l", explanation: "여유 공간을 확인하고 임시 파일을 지운다", risk: "danger",
        steps: [{ op: null, text: "df -h", risk: "normal" }, { op: "and", text: "rm -rf /tmp/x", risk: "danger" },
          { op: "or", text: "echo 실패", risk: "normal" }, { op: "then", text: "ls", risk: "normal" }, { op: "pipe", text: "wc -l", risk: "normal" }] });
      return { kind: "reply", content: "대기" };
    });
    await render(props);
    await type("정리"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    expect(fields(article)).toEqual(["디스크 확인", "위험", "웹 서버", "/srv", "여유 공간을 확인하고 임시 파일을 지운다",
      "df -h", "rm -rf /tmp/x", "echo 실패", "ls", "wc -l", "df -h && rm -rf /tmp/x || echo 실패; ls | wc -l"]);
    expect(article?.querySelector(".a01-command-explanation")?.textContent).toContain("모델 작성");
    expect([...article!.querySelectorAll('[aria-label="단계"] li')].map((step) => step.textContent))
      .toEqual(["df -h", "성공하면rm -rf /tmp/x위험", "실패하면echo 실패", "이어서ls", "출력 전달wc -l"]);
    expect(fold(article, "원문")?.open).toBe(false);
  });

  it("셸 미확인 대상은 배지를 달고 비ASCII 공백을 코드로 드러낸다", async () => {
    const props = setup();
    props.onSendChat.mockImplementation(async (_, event) => {
      event({ ...pending, command: "ls\u00a0-l", title: "목록", shellKnown: false, risk: "normal", steps: [{ op: null, text: "ls\u00a0-l", risk: "normal" }] });
      return { kind: "reply", content: "대기" };
    });
    await render(props);
    await type("확인"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    expect(fields(article)).toEqual(["목록", "셸 미확인", "웹 서버", "/srv", "ls\\u{a0}-l", "ls\\u{a0}-l"]);
    expect(article?.querySelector(".a01-card-head")?.textContent).toContain("모델 작성");
  });

  it("분해 불가 명령은 원문을 펼치고 배지를 단다", async () => {
    const props = setup();
    props.onSendChat.mockImplementation(async (_, event) => {
      event({ ...pending, command: "echo $(id)", title: "echo $(id)", steps: null, risk: "danger" });
      return { kind: "reply", content: "대기" };
    });
    await render(props);
    await type("확인"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    expect(fields(article)).toEqual(["echo $(id)", "분해 불가", "웹 서버", "/srv", "echo $(id)"]);
    expect(article?.querySelector('[aria-label="단계"]')).toBeNull();
    expect(article?.querySelector('pre[data-field="command"]')?.closest("details")).toBeNull();
  });

  it("한 응답의 명령은 묶음 카드 하나에 항목별 버튼과 모두 실행·모두 거부로 그린다", async () => {
    const props = setup();
    const onDecideCommand = vi.fn<NonNullable<AiPanelProps["onDecideCommand"]>>().mockResolvedValue(undefined);
    const onDecideAll = vi.fn<NonNullable<AiPanelProps["onDecideAll"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => {
      for (const index of [0, 1, 2]) event({ ...pending, callId: String(index + 1), title: `명령 ${index + 1}`, index, count: 3 });
      return new Promise<ChatReply>(() => {});
    });
    await render({ ...props, onDecideCommand, onDecideAll });
    await type("확인"); await click("전송");
    const batch = host.querySelector('section[aria-label="명령 묶음"]')!;
    expect(batch.querySelector(".a01-card-head")?.textContent).toContain("명령 3개");
    const items = [...batch.querySelectorAll('article[aria-label="명령"]')];
    expect(items.map((item) => item.querySelector('[data-field="title"]')?.textContent)).toEqual(["명령 1", "명령 2", "명령 3"]);
    const run = (item: Element) => [...item.querySelectorAll("button")].find((element) => element.textContent === "실행")!;
    await act(async () => { run(items[2]).click(); });
    const [[conversationId]] = props.onSendChat.mock.calls.map(([request]) => [request.conversationId]);
    expect(onDecideCommand).toHaveBeenCalledWith(conversationId, "3", true);
    // 정한 항목만 잠긴다.
    expect(items.map((item) => run(item).disabled)).toEqual([false, false, true]);
    await click("모두 거부");
    expect(onDecideAll).toHaveBeenCalledWith(conversationId, "1", ["1", "2"], false);
    const states = () => items.map((item) => item.querySelector('[role="status"]')?.textContent);
    // 묶음 결정은 아직 정하지 않은 항목에만 적용된다.
    expect(states()).toEqual(["거부 예정", "거부 예정", "실행 예정"]);
    expect(button("모두 실행")).toBeUndefined();
    // 미리 정한 결정은 반대 버튼으로 바꿀 수 있다.
    await act(async () => { run(items[0]).click(); });
    expect(onDecideCommand).toHaveBeenLastCalledWith(conversationId, "1", true);
    expect(states()).toEqual(["실행 예정", "거부 예정", "실행 예정"]);
  });

  it("한 항목을 먼저 실행한 뒤 모두 거부는 남은 항목 전체에 적용되고, 턴이 끝나면 남은 카드는 중단됨이다", async () => {
    const props = setup();
    const end = Promise.withResolvers<ChatReply>();
    const onDecideCommand = vi.fn<NonNullable<AiPanelProps["onDecideCommand"]>>().mockResolvedValue(undefined);
    const onDecideAll = vi.fn<NonNullable<AiPanelProps["onDecideAll"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => {
      for (const index of [0, 1, 2]) event({ ...pending, callId: String(index + 1), index, count: 3 });
      return end.promise;
    });
    await render({ ...props, onDecideCommand, onDecideAll });
    await type("확인"); await click("전송");
    const items = [...host.querySelectorAll('section[aria-label="명령 묶음"] article')];
    const states = () => items.map((item) => item.querySelector('[role="status"]')?.textContent);
    await act(async () => { [...items[0].querySelectorAll("button")].find((element) => element.textContent === "실행")!.click(); });
    await click("모두 거부");
    expect(onDecideAll).toHaveBeenCalledWith(expect.any(Number), "1", ["2", "3"], false);
    expect(states()).toEqual(["실행 예정", "거부 예정", "거부 예정"]);
    const event = props.onSendChat.mock.calls[0][1];
    await act(async () => { event({ ...pending, count: 3, status: "running" }); event({ ...pending, callId: "3", index: 2, count: 3, status: "queued" }); });
    await act(async () => { end.resolve({ kind: "error", message: "대화 요청이 취소되었습니다" }); });
    // 취소 뒤에는 백엔드의 마지막 카드가 오지 않으므로 로컬 사이드의 실행 중 카드는 끝낸 것(중단됨), 실행 전 카드도 중단됨이 된다.
    expect(states()).toEqual(["중단됨", "중단됨", "중단됨"]);
    await act(async () => { event({ ...pending, count: 3, status: "unconfirmed" }); });
    expect(states()).toEqual(["종료 미확인", "중단됨", "중단됨"]);
    expect(items.every((item) => !item.querySelector("button"))).toBe(true);
  });

  it("단일 명령은 머리 버튼이 없고 자동 항목에는 버튼이 없다", async () => {
    const props = setup();
    const onDecideAll = vi.fn<NonNullable<AiPanelProps["onDecideAll"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => {
      event(pending);
      event({ ...pending, callId: "2", batchId: "2", status: "queued", verdict: "auto" });
      return new Promise<ChatReply>(() => {});
    });
    await render({ ...props, onDecideCommand: vi.fn(), onDecideAll });
    await type("확인"); await click("전송");
    expect(host.querySelector('section[aria-label="명령 묶음"]')).toBeNull();
    expect(button("모두 실행")).toBeUndefined();
    const [single, auto] = host.querySelectorAll('article[aria-label="명령"]');
    expect(single.querySelector("button")).not.toBeNull();
    expect(auto.querySelector("button")).toBeNull();
  });

  it("화면 요청에는 활성 탭 화면을 요청 ID와 함께 돌려준다", async () => {
    const props = setup();
    const screen = { tab: "셸", kind: "terminal", text: "$ ls" };
    const readScreen = vi.fn(() => screen);
    const onScreen = vi.fn<NonNullable<AiPanelProps["onScreen"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (request, event) => {
      event({ kind: "screenRequest", requestId: 7 });
      expect(onScreen).toHaveBeenCalledWith(request.conversationId, 7, screen);
      return { kind: "reply", content: "ls 결과" };
    });
    await render({ ...props, readScreen, onScreen });
    await type("이거 봐 줘"); await click("전송");
    expect(onScreen).toHaveBeenCalledTimes(1);
    expect(readScreen).toHaveBeenCalledWith(Math.floor(8192 * 4 * .15));
  });
});

describe("메인 터미널 모드", () => {
  const tab = { sessionId: "s1", name: "로컬 1", kind: "local", profileId: null } as const;
  const web = { sessionId: "s2", name: "웹", kind: "ssh", profileId: "web" } as const;
  const typed = "ls; command printf '\\033]7711;n1;%s\\007' \"$?\"";
  const main = { kind: "command", callId: "1", target: "로컬 1", command: typed, cwd: null, status: "running", code: null, detail: null, output: null,
    title: "목록", explanation: null, steps: [{ op: null, text: "ls", risk: "normal" }], risk: "normal", shellKnown: true,
    batchId: "1", index: 0, count: 1, verdict: "ask", suggestion: null, lastLine: "user@host:~$" } as const;
  const change = async (label: string, value: string) => {
    const element = host.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`)!;
    await act(async () => { element.value = value; element.dispatchEvent(new Event("change", { bubbles: true })); });
  };

  it("포커스 탭으로 보내고 카드에 탭 이름, 마지막 줄, 셸 상태 미확인 배지, 입력 원문과 중지가 있다", async () => {
    const props = setup();
    const end = Promise.withResolvers<ChatReply>();
    const onCancel = vi.fn<NonNullable<AiPanelProps["onCancel"]>>().mockResolvedValue(undefined);
    const onPlace = vi.fn();
    props.onSendChat.mockImplementation(async (_, event) => { event(main); return end.promise; });
    await render({ ...props, onCancel, place: "main", onPlace, terminalTabs: [tab, web], focusedSession: "s1" });
    expect(host.querySelector<HTMLSelectElement>('select[aria-label="실행 위치"]')?.value).toBe("main");
    await change("실행 위치", "side");
    expect(onPlace).toHaveBeenCalledWith("side");
    await type("목록 보여 줘"); await click("전송");
    expect(props.onSendChat.mock.calls[0][0].terminal).toEqual(tab);
    const article = host.querySelector('article[aria-label="명령"]');
    expect(fields(article)).toEqual(["목록", "셸 상태 미확인", "로컬 1", "user@host:~$", "ls", typed]);
    // 화면을 읽지 못한 카드는 마지막 줄 대신 상태를 보인다.
    await act(async () => { props.onSendChat.mock.calls[0][1]({ ...main, callId: "2", batchId: "2", lastLine: null }); });
    expect(fields(host.querySelectorAll('article[aria-label="명령"]')[1])).toContain("마지막 줄 없음");
    await click("중지");
    expect(onCancel).toHaveBeenCalledWith(props.onSendChat.mock.calls[0][0].conversationId, props.onSendChat.mock.calls[0][0].requestId);
    await act(async () => { end.resolve({ kind: "reply", content: "끝" }); });
    // 메인 카드는 로컬 탭이어도 턴이 끝날 때 실행 중이면 종료 미확인이다.
    expect(article?.querySelector('[role="status"]')?.textContent).toBe("종료 미확인");
  });

  it("고른 탭으로 보내고, 대상 탭이 없으면 보내지 않으며 사이드 위치는 탭을 보내지 않는다", async () => {
    const props = setup();
    await render({ ...props, place: "main", onPlace: vi.fn(), terminalTabs: [tab, web], focusedSession: null });
    await type("확인"); await click("전송");
    expect(props.onSendChat).not.toHaveBeenCalled();
    expect(host.textContent).toContain("대상 터미널 탭 없음");
    await change("대상 탭", "s2");
    await type("확인"); await click("전송");
    expect(props.onSendChat.mock.calls[0][0].terminal).toEqual(web);
    // 고른 탭이 목록에서 사라지면 포커스 탭으로 보낸다.
    await render({ ...props, place: "main", onPlace: vi.fn(), terminalTabs: [tab], focusedSession: "s1" });
    await type("확인"); await click("전송");
    expect(props.onSendChat.mock.calls[1][0].terminal).toEqual(tab);
    await render({ ...props, place: "side", onPlace: vi.fn(), terminalTabs: [tab], focusedSession: "s1" });
    expect(host.querySelector('select[aria-label="대상 탭"]')).toBeNull();
    await type("확인"); await click("전송");
    expect(props.onSendChat.mock.calls[2][0]).not.toHaveProperty("terminal");
  });
});

describe("MCP 카드", () => {
  const mcp = { kind: "command", callId: "1", target: "MCP fx", command: "{\"text\":\"hi\"}", cwd: null, status: "pending", code: null, detail: null, output: null,
    title: "echo", explanation: null, steps: null, risk: "normal", shellKnown: true,
    batchId: "1", index: 0, count: 1, verdict: "ask", suggestion: "mcp:fx__echo", remote: true } as const;

  it("셸 판정 배지와 모델 작성 태그 없이 항상 허용 버튼 하나를 보이고, 턴이 끝날 때 실행 중이면 종료 미확인이다", async () => {
    const props = setup();
    const end = Promise.withResolvers<ChatReply>();
    const onAllowAlways = vi.fn<NonNullable<AiPanelProps["onAllowAlways"]>>().mockResolvedValue(undefined);
    props.onSendChat.mockImplementation(async (_, event) => { event(mcp); return end.promise; });
    await render({ ...props, onAllowAlways, onDecideCommand: vi.fn().mockResolvedValue(undefined) });
    await type("echo"); await click("전송");
    const article = host.querySelector('article[aria-label="명령"]');
    const head = article?.querySelector(".a01-card-head")?.textContent ?? "";
    expect(head).not.toContain("모델 작성");
    expect(head).not.toContain("분해 불가");
    expect(head).not.toContain("셸 미확인");
    expect(button("이 대상에서 항상 허용")).toBeUndefined();
    expect(button("모든 대상에서 항상 허용")).toBeUndefined();
    await click("항상 허용");
    expect(onAllowAlways).toHaveBeenCalledWith(expect.any(Number), "1", "all");
    const event = props.onSendChat.mock.calls[0][1];
    await act(async () => { event({ ...mcp, status: "running" }); end.reject(new Error("취소됨")); });
    expect(article?.querySelector('[role="status"]')?.textContent).toBe("종료 미확인");
  });
});
