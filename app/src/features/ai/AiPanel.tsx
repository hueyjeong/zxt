import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode, type RefObject } from "react";
import {
  Activity, ArrowUp, Ban, Check, ChevronDown, CircleAlert, CircleCheck, CircleHelp, ClipboardPaste, Cloud, Copy, Crosshair, Ellipsis,
  Folder, Globe, History, Inbox, LoaderCircle, Play, RefreshCw, Scissors, Server, ShieldAlert, ShieldCheck, ShieldOff, Sparkles, Square, SquarePen,
  SquareTerminal, TextCursorInput, TextSelect, X,
} from "lucide-react";
import { copyText, readText } from "../ui/clipboard";
import { IconButton, type MenuItem } from "../ui/controls";
import { useContextMenu } from "../ui/useContextMenu";
import { AnchoredMenu, useAnchoredMenu } from "./AnchoredMenu";
import { AiSettingsDialog } from "./AiSettingsDialog";
import { DeleteDialog } from "../connections/DeleteDialog";
import { ModelPicker, type PickerModel } from "./ModelPicker";
import { ContextRing } from "./ContextRing";
import { refersToScreen } from "./screen";
import type { AgentEvent, AgentRequest, CommandCard, CommandOp, ConversationSummary, ExecutionPlace, PermissionMode } from "./contracts";
import {
  executionActive, PERMISSION_MODES, type AiPanelProps, type ChatMessage, type ExecutionPhase, type ExecutionStatus, type Proposal,
  type ProposalTarget, type RecordedDecision,
} from "./contracts";
import { SessionSelection, type SessionSelectionProps } from "./SessionSelection";
import "./ai.css";

let nextAgentId = 0;
type ChatState = { kind: "idle" } | { kind: "sending"; content: string; seq: number } | { kind: "failed"; message: string };
type ProposalState = { kind: "idle" } | { kind: "requesting" } | { kind: "failed" };
type DecisionState = RecordedDecision | "reviewing" | "failed";
type Entry = Readonly<{ seq: number; message: ChatMessage }>;
type CommandEntry = Readonly<{ seq: number; conversationId: number; card: CommandCard }>;
/** 대화에 보이는 스킬 읽기 한 줄이다. */
type SkillEntry = Readonly<{ seq: number; text: string }>;
type ConversationMenu = Readonly<{ kind: "card"; id: string } | { kind: "message"; seq: number; selection: string }>;

const EXECUTION_LABEL: Record<ExecutionPhase, string> = {
  starting: "채널 연결 중",
  pairing: "연결 코드 대기",
  waitingClaim: "중앙 셸 예약 키 대기",
  awaitingStart: "작업 시작 대기",
  running: "실행 중",
  stopRequested: "중지 요청됨",
  exited: "종료됨",
  unconfirmed: "종료 확인 불가",
  failed: "실행 실패",
};

// 채널 연결 → 연결 코드 → 예약 키 → 실행 → 종료
const EXECUTION_STEPS = 5;
const EXECUTION_STEP: Record<ExecutionPhase, number> = {
  starting: 0, pairing: 1, waitingClaim: 2, awaitingStart: 3, running: 3, stopRequested: 3,
  exited: 4, unconfirmed: 4, failed: 4,
};

function commandLabel({ status, code, detail }: CommandCard) {
  switch (status) {
    case "pending": return "승인 대기";
    case "queued": return "대기";
    case "running": return "실행 중";
    case "exited": return `종료 코드 ${code}`;
    case "failed": return "실패";
    case "rejected": return "거부됨";
    case "skipped": return `실행 안 함(${detail ?? ""})`;
    case "cancelled": return "중단됨";
    case "unconfirmed": return "종료 미확인";
  }
}

/** 위험·분해 불가 항목은 묶음 결정에서 빼고 항목별로만 정한다. */
const bulk = (card: CommandCard) => card.risk !== "danger" && !!card.steps;

const STEP_OP: Record<CommandOp, string> = { and: "성공하면", or: "실패하면", then: "이어서", pipe: "출력 전달", background: "동시에" };

function commandTone({ status, code }: CommandCard) {
  if (status === "pending" || status === "unconfirmed") return "reviewing";
  if (status === "exited" && code === 0) return "approved";
  if (status === "exited" || status === "failed") return "failed";
  return status === "rejected" ? "rejected" : undefined;
}

const DECISION_LABEL: Record<DecisionState | "closed", string> = {
  reviewing: "기록 중", approved: "승인됨", rejected: "거절됨", cancelled: "취소됨", failed: "기록 실패", closed: "검토 종료",
};

// 일반 공백(U+0020)이 아닌 유니코드 공백도 코드로 드러낸다. 셸마다 구분자 여부가 달라서다.
function blockText(value: string) {
  return value.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]|(?! )\p{Zs}/gu, (character) =>
    character === "\n" || character === "\t" ? character
      : `\\u{${character.codePointAt(0)?.toString(16)}}`);
}

function targetKey({ targetId, generation }: ProposalTarget | Proposal["target"]) {
  return JSON.stringify([targetId, generation]);
}

function visibleText(value: string) {
  return value.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]|(?! )\p{Zs}/gu, (character) =>
    `\\u{${character.codePointAt(0)?.toString(16)}}`);
}

/** 요소 안에서 고른 글자다. 선택이 요소 밖으로 걸치면 빈 문자열이다. */
function selectedText(element: HTMLElement) {
  const selection = element.ownerDocument.getSelection();
  if (!selection || selection.isCollapsed || !element.contains(selection.anchorNode) || !element.contains(selection.focusNode)) return "";
  return selection.toString();
}

/**
 * 입력창의 범위를 글자로 바꾼다. execCommand가 되면 실행 취소 기록에 남고 브라우저가 input 이벤트를 보낸다.
 * 안 되면 setRangeText 뒤 input 이벤트를 직접 보내 React onChange가 값을 받게 한다.
 * moveFocus가 false이면 포커스를 옮기지 않고 값만 넣는다.
 */
function replaceRange(element: HTMLTextAreaElement, text: string, start: number, end: number, moveFocus = true) {
  if (!text && start === end) return;
  const { ownerDocument } = element;
  // 포커스를 옮기지 않으면 execCommand가 다른 요소에 적용되므로 값만 바꾼다.
  if (moveFocus) element.focus();
  element.setSelectionRange(start, end);
  if (moveFocus && typeof ownerDocument.execCommand === "function" && ownerDocument.execCommand(text ? "insertText" : "delete", false, text)) return;
  element.setRangeText(text, start, end, "end");
  element.dispatchEvent(new Event("input", { bubbles: true }));
}

function menuKeys(open: () => void) {
  return (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      open();
    }
  };
}

export function AiPanel(props: AiPanelProps & { sessionSelection?: SessionSelectionProps; policyStatus?: ReactNode }) {
  const [modelName, setModelName] = useState("");
  const [selected, setSelected] = useState("");
  const [entries, setEntries] = useState<readonly Entry[]>([]);
  const [chat, setChat] = useState<ChatState>({ kind: "idle" });
  const defaultModel = props.defaultModel ?? props.models.find((key) => !props.modelOptions?.has(key));
  const model = modelName ? (props.models.includes(modelName) ? modelName : "") : defaultModel ?? "";
  const option = props.modelOptions?.get(model);
  const windowSize = option?.contextWindow ?? 8192;
  const conversation = useRef(0);
  const active = useRef<AgentRequest | null>(null);
  const latest = useRef<AgentRequest | null>(null);
  const [usage, setUsage] = useState<{ used: number; window: number }>();
  const [notice, setNotice] = useState("");
  // 메인 모드의 대상 탭이다. 비면 전송 시점의 포커스 탭이다.
  const [mainTab, setMainTab] = useState("");
  const place = props.place ?? "side";
  const stop = () => {
    const request = active.current;
    if (request) void props.onCancel?.(request.conversationId, request.requestId).catch((error) => setNotice(String(error)));
  };
  const [compacting, setCompacting] = useState(false);
  const [commands, setCommands] = useState<readonly CommandEntry[]>([]);
  const [skillReads, setSkillReads] = useState<readonly SkillEntry[]>([]);
  const screenBytes = Math.floor(windowSize * 4 * (windowSize < 16000 ? .15 : .25));
  const reset = props.onReset;
  const store = props.conversations;
  const saved = useRef<string>(crypto.randomUUID());
  const [savedList, setSavedList] = useState<readonly ConversationSummary[]>([]);
  const historyMenu = useAnchoredMenu<HTMLButtonElement>();
  const [deleting, setDeleting] = useState(false);
  useEffect(() => () => {
    active.current = latest.current = null;
    if (conversation.current) void reset?.(++nextAgentId).catch(() => {});
  }, [reset]);

  function begin() {
    if (!conversation.current) conversation.current = ++nextAgentId;
    const request = { conversationId: conversation.current, requestId: ++nextAgentId, providerId: option?.providerId ?? null, model: option?.model ?? model };
    active.current = request;
    latest.current = request;
    setNotice("");
    return request;
  }

  function events(request: AgentRequest) {
    return (event: AgentEvent) => {
      // 명령 카드는 대화 ID와 호출 ID로만 맞춘다. 새 턴이 먼저 시작돼도 앞 턴 카드의 마지막 상태는 반영한다.
      if (latest.current !== request && event.kind !== "command") return;
      if (event.kind === "usage") setUsage(event);
      else if (event.kind === "compacted") {
        setUsage({ used: event.after, window: windowSize });
        setNotice(`compact: ${event.before} → ${event.after}`);
      } else if (event.kind === "screenRequest") {
        void props.onScreen?.(request.conversationId, event.requestId, (event.sessionId ? props.readScreen?.(screenBytes, event.sessionId) : props.readScreen?.(screenBytes)) ?? null).catch(() => {});
      } else if (event.kind === "skillRead") {
        const text = `스킬 읽음: ${event.path ? `${event.name}/${event.path}` : event.name}`;
        setSkillReads((previous) => [...previous, { seq: ++sequence.current, text }]);
      } else if (event.kind === "command") {
        const { kind: _, ...card } = event;
        setCommands((previous) => {
          const index = previous.findIndex((entry) => entry.conversationId === request.conversationId && entry.card.callId === card.callId);
          if (index < 0) return latest.current === request ? [...previous, { seq: ++sequence.current, conversationId: request.conversationId, card }] : previous;
          return previous.map((entry, i) => i === index ? { ...entry, card } : entry);
        });
      } else if (event.kind === "saveFailed") setNotice(`대화 저장 실패: ${event.message}`);
      else setNotice(`compact 실패: ${event.message}`);
    };
  }

  async function compact() {
    if (active.current || !props.onCompact) return;
    const request = begin();
    setCompacting(true);
    try { await props.onCompact({ ...request, ...(store && { resume: saved.current }) }, events(request)); }
    catch (error) { if (active.current === request) setNotice(`compact 실패: ${String(error)}`); }
    finally { if (active.current === request) { active.current = null; setCompacting(false); } }
  }
  const target = props.targets.find((candidate) => targetKey(candidate) === selected);
  const attempted = useRef(new Set<string>());
  const order = useRef(new Map<string, number>());
  const sequence = useRef(0);
  const input = useRef<HTMLTextAreaElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const title = useId();
  const more = useAnchoredMenu<HTMLButtonElement>();
  const targetMenu = useAnchoredMenu<HTMLButtonElement>();
  const context = useContextMenu<"log" | "target">();
  const { policy } = props;
  const canReset = !compacting && chat.kind !== "sending" && (entries.length > 0 || chat.kind === "failed");

  useEffect(() => {
    // 맨 아래를 보고 있을 때만 새 내용으로 따라 내려간다.
    const element = scroller.current;
    if (!element) return;
    const follow = () => {
      if (stick.current) element.scrollTop = element.scrollHeight;
    };
    const observer = new MutationObserver(follow);
    observer.observe(element, { childList: true, subtree: true, characterData: true });
    return () => observer.disconnect();
  }, []);

  function newChat() {
    active.current = null;
    setCompacting(false);
    latest.current = null;
    conversation.current = ++nextAgentId;
    saved.current = crypto.randomUUID();
    void reset?.(conversation.current).catch((error) => setNotice(String(error)));
    setUsage(undefined);
    setNotice("");
    setEntries([]);
    setCommands([]);
    setSkillReads([]);
    setChat({ kind: "idle" });
    stick.current = true;
    input.current?.focus();
  }

  useLayoutEffect(() => {
    if (conversation.current && conversation.current === props.retiredConversationId) newChat();
  });

  function refreshSaved() {
    return store?.list().then((list = []) => { setSavedList(list); return list; }, (error) => { setNotice(String(error)); return []; });
  }

  /** 저장한 대화를 새 슬롯으로 연다. 다음 전송이 `resume`으로 백엔드 기록을 복원한다. */
  async function openSaved(id: string) {
    if (!store) return;
    try {
      const view = await store.open(id);
      newChat();
      saved.current = view.id;
      const restored: Entry[] = [];
      const cards: CommandEntry[] = [];
      for (const item of view.items) {
        const seq = ++sequence.current;
        if (item.kind === "message") restored.push({ seq, message: { role: item.role, content: item.content } });
        else {
          const { kind: _, ...card } = item.card;
          cards.push({ seq, conversationId: conversation.current, card });
        }
      }
      setEntries(restored);
      setCommands(cards);
    } catch (error) { setNotice(String(error)); }
  }

  async function deleteSaved() {
    await store!.remove(saved.current);
    newChat();
    await refreshSaved();
  }

  useEffect(() => {
    // 목록을 읽는 사이 사용자가 보냈거나 대화를 골랐으면 열지 않는다.
    void refreshSaved()?.then((list) => { if (list[0] && !conversation.current) void openSaved(list[0].id); });
    // 앱을 켤 때 한 번만 마지막 대화를 연다.
  }, []);

  /** 입력창의 커서 위치에 글자를 넣는다. 전송 중에는 넣지 않는다. */
  function insertDraft(text: string) {
    const element = input.current;
    if (!element || element.readOnly) return;
    replaceRange(element, text, element.selectionStart, element.selectionEnd);
  }

  function chooseTarget(key: string) {
    targetMenu.anchor.current?.focus();
    if (key === selected && target) return;
    setSelected(key);
    const next = props.targets.find((candidate) => targetKey(candidate) === key);
    props.onSelectTarget?.(next ? { targetId: next.targetId, generation: next.generation } : null);
  }

  const targetName = target ? `${visibleText(target.label)} (${visibleText(target.targetId)})` : "선택 안 함";
  const targetItems: MenuItem[] = [
    ...props.targets.map((candidate) => ({
      label: `${visibleText(candidate.label)} (${visibleText(candidate.targetId)})`,
      icon: target && targetKey(candidate) === selected ? Check : undefined,
      onSelect: () => chooseTarget(targetKey(candidate)),
    })),
    ...(target ? [{ kind: "separator" as const }, { label: "대상 선택 해제", icon: X, onSelect: () => chooseTarget("") }] : []),
  ];
  function logItems(): MenuItem[] {
    const transcript = entries.map(({ message }) => `${message.role === "user" ? "나" : "AI"}: ${message.content}`).join("\n\n");
    return [
      { label: "대화 복사", icon: Copy, disabled: entries.length === 0, onSelect: () => copyText(transcript) },
      { label: "새 대화", icon: SquarePen, disabled: !canReset, onSelect: newChat },
    ];
  }
  const savedItems: MenuItem[] = [
    ...savedList.map((item) => ({
      label: `${item.title || "제목 없음"} · ${item.model ? `${item.model} · ` : ""}${new Date(item.updated).toLocaleString("ko-KR", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" })}`,
      icon: item.id === saved.current ? Check : undefined, disabled: chat.kind === "sending" || compacting, onSelect: () => void openSaved(item.id),
    })),
    ...(savedList.length ? [{ kind: "separator" as const }] : []),
    { label: "현재 대화 삭제", icon: X, disabled: !canReset || !savedList.some((item) => item.id === saved.current), onSelect: () => setDeleting(true) },
  ];
  const moreItems: MenuItem[] = [
    { kind: "label", label: "조회 승인 정책" },
    policy?.blocked
      ? { label: "조회 승인 차단 해제", icon: ShieldCheck, disabled: policy.saving, onSelect: () => policy.onChange(false) }
      : { label: "조회 승인 차단", icon: ShieldOff, disabled: !policy || policy.saving, onSelect: () => policy?.onChange(true) },
  ];

  return (
    <section className="workspace-chat a01-chat" aria-labelledby={title}>
      <header className="a01-head">
        <h2 id={title}>AI</h2>
        {policy?.blocked && <span className="a01-head-badge"><ShieldAlert aria-hidden="true" />승인 차단</span>}
        <div className="a01-head-actions">
          <IconButton icon={SquarePen} label="새 대화" disabled={!canReset} onClick={newChat} />
          {store && <button type="button" ref={historyMenu.anchor} className="icon-button" aria-label="대화 목록" title="대화 목록"
            aria-haspopup="menu" aria-expanded={historyMenu.open} onClick={() => { if (!historyMenu.open) void refreshSaved(); historyMenu.toggle(); }}
            onKeyDown={menuKeys(historyMenu.show)}><History aria-hidden="true" /></button>}
          {historyMenu.open && <AnchoredMenu anchor={historyMenu.anchor} align="end" items={savedItems} label="대화 목록" onClose={historyMenu.close} />}
          {deleting && <DeleteDialog name={savedList.find((item) => item.id === saved.current)?.title || "제목 없음"} onDelete={deleteSaved}
            onClose={() => setDeleting(false)} />}
          {props.onOpenCliReview && <IconButton icon={Inbox} label="CLI 제안 가져오기" disabled={!target}
            onClick={props.onOpenCliReview} />}
          {props.onRefresh && <IconButton icon={RefreshCw} label="모델 및 대상 새로고침" onClick={props.onRefresh} />}
          <button type="button" ref={more.anchor} className="icon-button" aria-label="더보기" title="더보기"
            aria-haspopup="menu" aria-expanded={more.open} onClick={more.toggle} onKeyDown={menuKeys(more.show)}>
            <Ellipsis aria-hidden="true" />
          </button>
          {more.open && <AnchoredMenu anchor={more.anchor} align="end" items={moreItems} label="더보기" onClose={more.close} />}
        </div>
      </header>
      {props.policyStatus && <div className="a01-notice">{props.policyStatus}</div>}
      <div className="a01-scroll" ref={scroller} onScroll={(event) => {
        const element = event.currentTarget;
        stick.current = element.scrollHeight - element.scrollTop - element.clientHeight < 48;
      }} onContextMenu={(event) => context.open(event, "log", "대화 기록 메뉴")}
      onKeyDown={(event) => context.open(event, "log", "대화 기록 메뉴")}>
        <Conversation key={JSON.stringify([selected, !!target, target && props.policyVersion])} model={option ? (option.ollama ? option.model : "") : model} target={target}
          entries={entries} chat={chat} order={order.current} nextSeq={() => ++sequence.current} fallbackFocus={input}
          onStop={props.onCancel && stop} onInsertDraft={insertDraft} commands={commands} skillReads={skillReads} onDecideCommand={props.onDecideCommand && ((entry, allow) =>
            props.onDecideCommand!(entry.conversationId, entry.card.callId, allow))}
          onDecideAll={props.onDecideAll && ((entry, allow, callIds) => props.onDecideAll!(entry.conversationId, entry.card.batchId, callIds, allow))}
          onAllowAlways={props.onAllowAlways && ((entry, scope) => props.onAllowAlways!(entry.conversationId, entry.card.callId, scope))}
          proposals={props.proposals} history={props.history} attempted={attempted.current}
          execution={props.execution} onExecuteProposal={props.onExecuteProposal} onStopExecution={props.onStopExecution}
          onRequestProposal={props.onRequestProposal} onDecideProposal={props.onDecideProposal} onReadDecision={props.onReadDecision} />
      </div>
      <div className="a01-bottom">
        {props.targetError && <p className="a01-inline-alert" role="alert">{props.targetError}</p>}
        {props.modelError && <p className="a01-inline-alert" role="alert">{props.modelError}</p>}
        {chat.kind === "failed" && <p className="a01-inline-alert" role="alert">전송 실패: {chat.message}</p>}
        {notice && <p role="status">{notice}</p>}
        <Composer models={props.models} options={props.modelOptions} model={model} onModelChange={(name) => {
          if (name !== model) newChat();
          setModelName(name);
          props.onChooseModel?.(name);
        }} refresh={props.onRefresh} compacting={compacting} input={input} chat={chat} mode={props.permissionMode} onMode={props.onPermissionMode}
          place={props.onPlace && (place === "main" || !!props.terminalTabs?.length) && <>
            <select className="a01-chip" aria-label="실행 위치" value={place} onChange={(event) => props.onPlace?.(event.target.value as ExecutionPlace)}>
              <option value="side">사이드</option>
              <option value="main">메인</option>
            </select>
            {place === "main" && <select className="a01-chip a01-target" aria-label="대상 탭" value={mainTab} onChange={(event) => setMainTab(event.target.value)}>
              <option value="">포커스 탭</option>
              {(props.terminalTabs ?? []).map((tab) => <option key={tab.sessionId} value={tab.sessionId}>{tab.name}</option>)}
            </select>}
          </>}
          onSend={async (content, attach) => {
            if (active.current) return false;
            const request = begin();
            setModelName(model);
            stick.current = true;
            // 이번 턴의 명령 카드가 사용자 메시지 뒤에 오도록 순번을 먼저 잡는다.
            const user = ++sequence.current;
            setChat({ kind: "sending", content, seq: user });
            try {
              const screen = attach ? props.readScreen?.(screenBytes) : null;
              if (attach && !screen) throw new Error("첨부할 활성 화면이 없습니다");
              const tabs = props.terminalTabs ?? [];
              // 고른 탭이 닫히거나 재연결돼 목록에 없으면 포커스 탭으로 보낸다.
              const chosen = tabs.some((tab) => tab.sessionId === mainTab) ? mainTab : props.focusedSession;
              const terminal = place === "main" ? tabs.find((tab) => tab.sessionId === chosen) : undefined;
              if (place === "main" && !terminal) throw new Error("대상 터미널 탭 없음");
              const reply = await props.onSendChat({ ...request, text: content, ...(screen && { screen }), ...(terminal && { terminal }),
                ...(store && { resume: saved.current }) }, events(request));
              if (active.current !== request) return false;
              if (reply.kind === "reply") {
                const assistant = ++sequence.current;
                setEntries([...entries, { seq: user, message: { role: "user", content, ...(screen && { screen }) } },
                  { seq: assistant, message: { role: "assistant", content: reply.content } }]);
                setChat({ kind: "idle" });
                return true;
              }
              setChat({ kind: "failed", message: reply.message });
            } catch (error) {
              if (active.current === request) setChat({ kind: "failed", message: String(error) });
            } finally {
              if (active.current === request) active.current = null;
              // 턴이 끝나면 실행 전 카드는 실행되지 않는다. 취소 뒤에는 백엔드의 마지막 카드가 오지 않으므로, 실행 중 카드는
              // 로컬 사이드 명령이면 끝낸 것(중단됨), 원격·MCP·메인 터미널이면 종료 미확인이다.
              setCommands((previous) => previous.map((entry) => {
                if (entry.conversationId !== request.conversationId || entry.seq <= user) return entry;
                const { status } = entry.card;
                if (status === "pending" || status === "queued") return { ...entry, card: { ...entry.card, status: "cancelled" } };
                if (status !== "running") return entry;
                return { ...entry, card: { ...entry.card, status: entry.card.remote || entry.card.lastLine !== undefined ? "unconfirmed" : "cancelled" } };
              }));
            }
            return false;
          }}>
          {model && props.onCompact && <ContextRing key={latest.current?.requestId ?? conversation.current} used={usage?.used ?? 0} window={option?.contextWindow ?? usage?.window ?? windowSize}
            disabled={!entries.length || compacting || chat.kind === "sending"} onCompact={() => void compact()} />}
          {active.current && props.onCancel && <button type="button" className="a01-chip" onClick={stop}>대화 요청 취소</button>}
          {props.targets.length > 0 && <>
            <button type="button" ref={targetMenu.anchor} className="a01-chip" data-active={!!target || undefined}
              aria-label={`조회 대상: ${targetName}`} title={target ? targetName : undefined}
              aria-haspopup="menu" aria-expanded={targetMenu.open} onClick={targetMenu.toggle}
              onContextMenu={(event) => context.open(event, "target", "조회 대상")}
              onKeyDown={(event) => { if (!context.open(event, "target", "조회 대상")) menuKeys(targetMenu.show)(event); }}>
              <Crosshair aria-hidden="true" />
              <span className="a01-chip-text">{target ? visibleText(target.label) : "대상 선택"}</span>
              <ChevronDown className="a01-chip-caret" aria-hidden="true" />
            </button>
            {targetMenu.open && <AnchoredMenu anchor={targetMenu.anchor} placement="above" items={targetItems}
              label="조회 대상" onClose={targetMenu.close} />}
          </>}
          {props.sessionSelection && <SessionSelection {...props.sessionSelection}
            visible={props.sessionSelection.visible !== false} />}
        </Composer>
      </div>
      {context.element((source) => source === "log" ? logItems() : targetItems)}
    </section>
  );
}

function Composer({ models, options, refresh, compacting, model, onModelChange, input, chat, mode, onMode, place, onSend, children }: {
  place?: ReactNode;
  options: AiPanelProps["modelOptions"];
  refresh?: () => void;
  compacting: boolean;
  models: readonly string[];
  model: string;
  onModelChange: (model: string) => void;
  input: RefObject<HTMLTextAreaElement | null>;
  chat: ChatState;
  mode?: PermissionMode;
  onMode?: (mode: PermissionMode) => void;
  onSend: (content: string, attach: boolean) => Promise<boolean>;
  children: ReactNode;
}) {
  const [draft, setDraft] = useState("");
  const [attachment, setAttachment] = useState<boolean | null>(null);
  const attach = attachment ?? refersToScreen(draft);
  const label = options?.get(model)?.label ?? model;
  // 좁은 도구줄에서는 프로바이더와 조직 경로를 빼고 모델 이름만 보인다. 전체 이름은 title과 aria-label에 둔다.
  const shortModel = options?.get(model)?.model.split("/").pop() || undefined;
  const sending = useRef(false);
  const pasting = useRef(false);
  const context = useContextMenu<null>();
  const modelMenu = useAnchoredMenu<HTMLButtonElement>();
  const modeMenu = useAnchoredMenu<HTMLButtonElement>();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const busy = compacting || chat.kind === "sending";

  useLayoutEffect(() => {
    const element = input.current;
    if (!element) return;
    element.style.height = "auto";
    element.style.height = `${Math.min(element.scrollHeight, 200)}px`;
  }, [draft, input]);

  async function submit() {
    if (!model || !draft.trim() || busy || sending.current) return;
    sending.current = true;
    input.current?.focus();
    const content = draft;
    setDraft("");
    try {
      if (!await onSend(content, attach)) setDraft(content);
      else setAttachment(null);
    } finally {
      sending.current = false;
    }
  }

  function paste(element: HTMLTextAreaElement) {
    if (pasting.current) return;
    pasting.current = true;
    const { value, selectionStart, selectionEnd } = element;
    void readText().then((text) => {
      // 권한 확인 등으로 늦게 온 응답은 그사이 입력창이 바뀌었으면 버린다. 포커스가 다른 곳에 있으면 값만 넣는다.
      if (!text || !element.isConnected || element.readOnly || element.value !== value) return;
      replaceRange(element, text, selectionStart, selectionEnd, element.ownerDocument.activeElement === element);
    }).finally(() => { pasting.current = false; });
  }

  // 메뉴 항목을 고르면 Menu가 입력창으로 포커스를 돌려 선택 영역이 그대로 남는다.
  function editItems(element: HTMLTextAreaElement): MenuItem[] {
    const selected = element.selectionStart !== element.selectionEnd;
    const selection = () => element.value.slice(element.selectionStart, element.selectionEnd);
    const items: MenuItem[] = [
      { label: "잘라내기", icon: Scissors, disabled: busy || !selected, onSelect: () => {
        if (element.readOnly) return;
        copyText(selection());
        replaceRange(element, "", element.selectionStart, element.selectionEnd);
      } },
      { label: "복사", icon: Copy, disabled: !selected, onSelect: () => copyText(selection()) },
      { label: "붙여넣기", icon: ClipboardPaste, disabled: busy, onSelect: () => paste(element) },
      { label: "모두 선택", icon: TextSelect, disabled: !element.value, onSelect: () => element.select() },
    ];
    if (draft.trim()) items.push({ kind: "separator" }, { label: "보내기", icon: ArrowUp, disabled: !model || busy, onSelect: () => void submit() });
    return items;
  }

  const pickerModels: PickerModel[] = models.map((key) => {
    const option = options?.get(key);
    return option
      ? { key, id: option.model, label: option.label, group: option.provider ?? (option.ollama ? "Ollama" : "외부 모델"), contextWindow: option.contextWindow, info: option.info }
      : { key, id: key, label: key, group: "로컬 Ollama" };
  });

  return <><form className="a01-composer" aria-label="메시지 작성" data-busy={busy || undefined} onSubmit={(event) => {
    event.preventDefault();
    void submit();
  }}>
    <div className="a01-context">{children}</div>
    <textarea ref={input} aria-label="메시지 입력" placeholder="메시지 입력" rows={1} value={draft}
      readOnly={busy} onChange={(event) => {
        setDraft(event.target.value);
        if (!event.target.value) setAttachment(null);
      }}
      onContextMenu={(event) => context.open(event, null, "입력 메뉴")} onKeyDown={(event) => {
        if (context.open(event, null, "입력 메뉴")) return;
        if (event.key !== "Enter" || event.shiftKey) return;
        // 한글 등 IME 조합을 확정하는 Enter는 전송하지 않는다.
        if (event.nativeEvent.isComposing || event.keyCode === 229) return;
        event.preventDefault();
        void submit();
      }} />
    <div className="a01-toolbar">
      <button type="button" className="a01-chip" aria-pressed={attach} data-active={attach || undefined} disabled={busy}
        onClick={() => setAttachment(!attach)}>화면 첨부</button>
      {place}
      {onMode && <>
        <button type="button" ref={modeMenu.anchor} className="a01-chip" data-active={mode !== "ask" || undefined}
          aria-label={`실행 모드: ${PERMISSION_MODES[mode ?? "ask"]}`} aria-haspopup="menu" aria-expanded={modeMenu.open}
          onClick={modeMenu.toggle} onKeyDown={menuKeys(modeMenu.show)}>
          <span className="a01-chip-text">{PERMISSION_MODES[mode ?? "ask"]}</span>
          <ChevronDown className="a01-chip-caret" aria-hidden="true" />
        </button>
        {modeMenu.open && <AnchoredMenu anchor={modeMenu.anchor} placement="above" label="실행 모드" onClose={modeMenu.close}
          items={(Object.entries(PERMISSION_MODES) as [PermissionMode, string][]).map(([value, label]) =>
            ({ label, icon: (mode ?? "ask") === value ? Check : undefined, onSelect: () => onMode(value) }))} />}
      </>}
      <button type="button" ref={modelMenu.anchor} className="a01-model" data-error={models.length === 0 || undefined}
        aria-label={`모델: ${models.length === 0 ? "없음" : label || "선택 안 함"}`} aria-haspopup="dialog"
        aria-expanded={modelMenu.open} disabled={busy}
        onClick={modelMenu.toggle} onKeyDown={menuKeys(modelMenu.show)}>
        {models.length === 0 ? <CircleAlert aria-hidden="true" /> : <Sparkles aria-hidden="true" />}
        <span title={label || undefined}>{models.length === 0 ? "모델 없음" : shortModel ?? (label || "모델 선택")}</span>
        <ChevronDown className="a01-chip-caret" aria-hidden="true" />
      </button>
      {modelMenu.open && <ModelPicker anchor={modelMenu.anchor} models={pickerModels} selected={model}
        onSelect={(key) => { onModelChange(key); input.current?.focus(); }}
        onSettings={() => setSettingsOpen(true)} onClose={modelMenu.close} />}
      <button type="submit" className="a01-send" aria-label="전송" aria-busy={busy || undefined}
        disabled={!model || !draft.trim() || busy}>
        {busy ? <LoaderCircle className="a01-spin" aria-hidden="true" /> : <ArrowUp aria-hidden="true" />}
      </button>
    </div>
    {context.element((_, element) => element instanceof HTMLTextAreaElement ? editItems(element) : [])}
  </form>{settingsOpen && <AiSettingsDialog onClose={() => { setSettingsOpen(false); refresh?.(); modelMenu.anchor.current?.focus(); }} />}</>;
}

function Conversation({ model, target, entries, chat, order, nextSeq, fallbackFocus, onStop, onInsertDraft, commands, skillReads, onDecideCommand, onDecideAll, onAllowAlways, proposals, history,
  attempted, execution, onExecuteProposal, onStopExecution, onRequestProposal, onDecideProposal, onReadDecision }:
  Pick<AiPanelProps, "proposals" | "history" | "execution" | "onExecuteProposal" | "onStopExecution" | "onRequestProposal" | "onDecideProposal" | "onReadDecision"> & {
    model: string;
    target: ProposalTarget | undefined;
    entries: readonly Entry[];
    chat: ChatState;
    order: Map<string, number>;
    nextSeq: () => number;
    fallbackFocus: RefObject<HTMLTextAreaElement | null>;
    onStop?: () => void;
    onInsertDraft: (text: string) => void;
    commands: readonly CommandEntry[];
    skillReads: readonly SkillEntry[];
    onDecideCommand?: (entry: CommandEntry, allow: boolean) => Promise<void>;
    onDecideAll?: (entry: CommandEntry, allow: boolean, callIds: readonly string[]) => Promise<void>;
    onAllowAlways?: (entry: CommandEntry, scope: "target" | "all") => Promise<void>;
    attempted: Set<string>;
  }) {
  const [request, setRequest] = useState<ProposalState>({ kind: "idle" });
  const [created, setCreated] = useState<Proposal[]>([]);
  const [decisions, setDecisions] = useState<ReadonlyMap<string, DecisionState>>(new Map());
  const [executing, setExecuting] = useState<string>();
  /** 카드 순번별로 보낸 결정이다. 실행되기 전까지 반대 결정으로 바꿀 수 있다. */
  const [choices, setChoices] = useState<ReadonlyMap<number, boolean>>(new Map());
  const [commandError, setCommandError] = useState("");
  const pending = useRef<AbortController | null>(null);
  const mounted = useRef(false);
  const proposeButton = useRef<HTMLButtonElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);
  const context = useContextMenu<ConversationMenu>();
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; pending.current?.abort(); pending.current = null; };
  }, []);

  const key = target && targetKey(target);
  const cards = new Map([...created, ...proposals]
    .filter((proposal) => targetKey(proposal.target) === key)
    .map((proposal) => [proposal.id, proposal]));
  const recorded = new Map(history?.map(({ proposal, decision }) => [proposal.id, decision]));
  for (const { proposal } of history ?? []) cards.set(proposal.id, proposal);
  for (const id of cards.keys()) if (!order.has(id)) order.set(id, nextSeq());

  const batches = new Map<string, CommandEntry[]>();
  for (const command of commands) {
    const key = `${command.conversationId}:${command.card.batchId}`;
    batches.set(key, [...batches.get(key) ?? [], command]);
  }
  const timeline = [
    ...entries.map((entry) => ({ seq: entry.seq, entry, proposal: undefined, command: undefined })),
    ...[...cards.values()].map((proposal) => ({ seq: order.get(proposal.id)!, entry: undefined, proposal, command: undefined })),
    ...[...batches.values()].map((command) => ({ seq: command[0].seq, entry: undefined, proposal: undefined, command })),
    ...skillReads.map(({ seq, text }) => ({ seq, entry: undefined, proposal: undefined, command: undefined, skill: text })),
  ].sort((a, b) => a.seq - b.seq);
  // 전송 중인 사용자 메시지 뒤에 이번 턴의 명령 카드를 둔다.
  const pendingSeq = chat.kind === "sending" ? chat.seq : Infinity;
  const before = timeline.filter(({ seq }) => seq < pendingSeq);
  const after = timeline.filter(({ seq }) => seq > pendingSeq);
  const offerProposal = !!target && (!!model || request.kind === "requesting");

  function keepRequestFocus() {
    const cancel = cancelButton.current;
    if (cancel && cancel.ownerDocument.activeElement === cancel) {
      const next = model ? proposeButton.current : fallbackFocus.current;
      next?.focus({ preventScroll: true });
    }
  }

  async function propose() {
    if (!model || !target || pending.current) return;
    const token = new AbortController();
    pending.current = token;
    setRequest({ kind: "requesting" });
    const { targetId, generation } = target;
    try {
      const result = await onRequestProposal({ model, target: { targetId, generation }, operation: "uptime" }, token.signal);
      if (pending.current !== token) return;
      keepRequestFocus();
      if (targetKey(result.target) !== key) {
        setRequest({ kind: "failed" });
      } else {
        setCreated((previous) => [...previous.filter((proposal) => proposal.id !== result.id), result]);
        setRequest({ kind: "idle" });
      }
    } catch {
      if (pending.current === token) {
        keepRequestFocus();
        setRequest({ kind: "failed" });
      }
    } finally {
      if (pending.current === token) pending.current = null;
    }
  }

  async function recordDecision(proposalId: string, button: HTMLElement, read: () => Promise<RecordedDecision | undefined>) {
    if (!mounted.current) return;
    if (button.ownerDocument.activeElement === button) button.closest("article")?.focus({ preventScroll: true });
    const mark = (state: DecisionState) => {
      if (mounted.current) setDecisions((previous) => new Map(previous).set(proposalId, state));
    };
    mark("reviewing");
    try {
      mark(await read() ?? "failed");
    } catch {
      mark("failed");
    }
  }

  function decide(proposal: Proposal, decision: "approve" | "reject" | "cancel", button: HTMLElement) {
    if (!mounted.current || attempted.has(proposal.id) || targetKey(proposal.target) !== key ||
      (decision === "approve" && proposal.kind !== "reviewable")) return;
    attempted.add(proposal.id);
    void recordDecision(proposal.id, button, () => onDecideProposal({ proposalId: proposal.id, decision }));
  }

  async function execute(proposal: Proposal) {
    if (!onExecuteProposal || executing) return;
    setExecuting(proposal.id);
    try {
      await onExecuteProposal(proposal.id, "uptime");
    } finally {
      if (mounted.current) setExecuting(undefined);
    }
  }

  function decisionOf(proposal: Proposal) {
    return recorded.get(proposal.id) ?? decisions.get(proposal.id) ?? (attempted.has(proposal.id) ? "closed" : undefined);
  }

  // 승인과 실행은 카드 단추로만 받는다. 메뉴가 열린 동안에도 지금 켜진 동작만 남긴다.
  function cardItems(proposal: Proposal, article: HTMLElement): MenuItem[] {
    const decision = decisionOf(proposal);
    const items: MenuItem[] = [];
    if (proposal.kind === "reviewable") {
      items.push({ label: "명령 복사", icon: Copy, onSelect: () => copyText(visibleText(proposal.displayCommand)) });
    }
    const place = [proposal.node, ...(proposal.ssm ? [proposal.ssm.profile, proposal.ssm.region] : [])].map(visibleText).join(" / ");
    items.push({ label: "대상 복사", icon: Copy, onSelect: () => copyText(place) });
    const record = (choice: "reject" | "cancel") => () => {
      article.focus({ preventScroll: true });
      decide(proposal, choice, article);
    };
    if (!decision) {
      items.push({ kind: "separator" }, { label: "거절", icon: X, onSelect: record("reject") }, { label: "취소", onSelect: record("cancel") });
    }
    if (decision === "failed" && onReadDecision) {
      items.push({ kind: "separator" }, { label: "다시 조회", icon: RefreshCw, onSelect: () => {
        article.focus({ preventScroll: true });
        void recordDecision(proposal.id, article, () => onReadDecision(proposal.id));
      } });
    }
    return items;
  }

  function messageItems(entry: Entry, selection: string): MenuItem[] {
    const { content, role } = entry.message;
    const items: MenuItem[] = [{ label: "복사", icon: Copy, onSelect: () => copyText(content) }];
    if (selection) items.push({ label: "선택 영역 복사", icon: TextSelect, onSelect: () => copyText(selection) });
    if (role === "user") {
      items.push({ label: "입력창에 넣기", icon: TextCursorInput, disabled: chat.kind === "sending", onSelect: () => onInsertDraft(content) });
    }
    return items;
  }

  function menuItems(source: ConversationMenu, element: HTMLElement): readonly MenuItem[] {
    if (source.kind === "card") {
      const proposal = cards.get(source.id);
      return proposal ? cardItems(proposal, element) : [];
    }
    const entry = entries.find(({ seq }) => seq === source.seq);
    return entry ? messageItems(entry, source.selection) : [];
  }

  function openMessageMenu(event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>, entry: Entry) {
    const source: ConversationMenu = { kind: "message", seq: entry.seq, selection: selectedText(event.currentTarget) };
    context.open(event, source, entry.message.role === "user" ? "내 메시지 메뉴" : "AI 메시지 메뉴");
  }

  function card(proposal: Proposal) {
    const decision = decisionOf(proposal);
    const active = execution !== undefined && executionActive(execution.phase);
    const KindIcon = proposal.kind === "reviewable" ? SquareTerminal : proposal.kind === "blocked" ? Ban : CircleHelp;
    const source: ConversationMenu = { kind: "card", id: proposal.id };
    return <article key={proposal.id} className="a01-card" data-kind={proposal.kind} aria-label="조회 제안" tabIndex={-1}
      onContextMenu={(event) => context.open(event, source, "조회 제안 메뉴")}
      onKeyDown={(event) => context.open(event, source, "조회 제안 메뉴")}>
      <header className="a01-card-head">
        <KindIcon className="a01-card-icon" aria-hidden="true" />
        {proposal.kind === "reviewable"
          ? <code className="a01-card-command" data-field="command">{visibleText(proposal.displayCommand)}</code>
          : <span className="a01-card-command">{proposal.kind === "blocked" ? "차단된 조회" : "미등록 조회"}</span>}
        {decision && <span className="a01-badge" data-state={decision} role="status" tabIndex={-1} ref={(status) => {
          if (status && status.ownerDocument.activeElement === status.closest("article")) status.focus({ preventScroll: true });
        }}>{DECISION_LABEL[decision]}</span>}
      </header>
      <div className="a01-card-target">
        <span className="a01-tag" title="대상"><Server aria-hidden="true" /><span data-field="node">{visibleText(proposal.node)}</span></span>
        {proposal.ssm && <>
          <span className="a01-tag" title="SSM 프로필"><Cloud aria-hidden="true" /><span data-field="profile">{visibleText(proposal.ssm.profile)}</span></span>
          <span className="a01-tag" title="리전"><Globe aria-hidden="true" /><span data-field="region">{visibleText(proposal.ssm.region)}</span></span>
        </>}
      </div>
      {proposal.kind === "reviewable" &&
        <p className="a01-card-text" data-field="interpretation">{visibleText(proposal.interpretation)}</p>}
      {!decision && <div className="a01-card-actions">
        {proposal.kind === "reviewable" && <button type="button" className="ui-button primary"
          onClick={(event) => decide(proposal, "approve", event.currentTarget)}><Check aria-hidden="true" />승인</button>}
        <button type="button" className="ui-button"
          onClick={(event) => decide(proposal, "reject", event.currentTarget)}><X aria-hidden="true" />거절</button>
        <button type="button" className="ui-button ghost"
          onClick={(event) => decide(proposal, "cancel", event.currentTarget)}>취소</button>
      </div>}
      {decision === "failed" && onReadDecision && <div className="a01-card-actions">
        <button type="button" className="ui-button" onClick={(event) => {
          if (decisions.get(proposal.id) === "failed") {
            void recordDecision(proposal.id, event.currentTarget, () => onReadDecision(proposal.id));
          }
        }}><RefreshCw aria-hidden="true" />다시 조회</button>
      </div>}
      {decision === "approved" && proposal.kind === "reviewable" && onExecuteProposal && !active &&
        targetKey(proposal.target) === key &&
        <div className="a01-card-actions">
          <button type="button" className="ui-button primary" disabled={!!executing} onClick={() => void execute(proposal)}>
            {executing === proposal.id
              ? <><LoaderCircle className="a01-spin" aria-hidden="true" />실행 요청 중</>
              : <><Play aria-hidden="true" />실행</>}
          </button>
        </div>}
      {execution?.proposalId === proposal.id && <Execution execution={execution} onStopExecution={onStopExecution} />}
    </article>;
  }

  /** 한 항목 또는 묶음의 대기 항목 전체를 정한다. 정한 항목만 잠근다. */
  async function decideCommand(command: CommandEntry, allow: boolean, all?: readonly CommandEntry[]) {
    // 묶음 결정은 화면에 보이고 아직 정하지 않은 항목에만, 항목 결정은 같은 결정이 아닐 때만 보낸다.
    const chosen = (all ?? [command]).filter(({ seq, card }) => card.status === "pending" && card.verdict === "ask"
      && (all ? !choices.has(seq) && bulk(card) : choices.get(seq) !== allow));
    const targets = chosen.map(({ seq }) => seq);
    const decide = all ? onDecideAll && (() => onDecideAll(command, allow, chosen.map(({ card }) => card.callId)))
      : onDecideCommand && (() => onDecideCommand(command, allow));
    if (!decide || !targets.length) return;
    const before = choices;
    setChoices((current) => new Map([...current, ...targets.map((seq) => [seq, allow] as const)]));
    setCommandError("");
    try {
      await decide();
    } catch (error) {
      if (!mounted.current) return;
      setCommandError(String(error));
      setChoices((current) => {
        const next = new Map(current);
        for (const seq of targets) if (before.has(seq)) next.set(seq, before.get(seq)!); else next.delete(seq);
        return next;
      });
    }
  }

  async function allowAlways(command: CommandEntry, scope: "target" | "all") {
    if (!onAllowAlways || choices.has(command.seq)) return;
    setChoices((current) => new Map([...current, [command.seq, true]]));
    setCommandError("");
    try {
      await onAllowAlways(command, scope);
    } catch (error) {
      if (!mounted.current) return;
      setCommandError(String(error));
      setChoices((current) => { const next = new Map(current); next.delete(command.seq); return next; });
    }
  }

  function commandCard(command: CommandEntry) {
    const { card } = command;
    const choice = card.status === "pending" ? choices.get(command.seq) : undefined;
    // MCP 카드의 제목은 서버의 도구 이름이고 원문은 인자라 셸 판정 배지를 붙이지 않는다.
    const mcp = !!card.suggestion?.startsWith("mcp:");
    return <article key={`c${command.seq}`} className="a01-card" data-kind="command" aria-label="명령" tabIndex={-1}>
      <header className="a01-card-head">
        <SquareTerminal className="a01-card-icon" aria-hidden="true" />
        <span className="a01-card-command" data-field="title" title="제목">{visibleText(card.title)}</span>
        {!mcp && <span className="a01-tag">모델 작성</span>}
        {!mcp && !card.shellKnown && <span className="a01-badge" data-state="failed" data-field="shell">셸 미확인</span>}
        {card.lastLine !== undefined && <span className="a01-badge" data-state="failed" data-field="terminalShell">셸 상태 미확인</span>}
        {!mcp && (!card.steps || card.steps.some((step) => step.risk === "danger"))
          && <span className="a01-badge" data-state="failed" data-field="risk">{card.steps ? "위험" : "분해 불가"}</span>}
        <span className="a01-badge" data-state={commandTone(card)} role="status">
          {choice === undefined ? commandLabel(card) : choice ? "실행 예정" : "거부 예정"}</span>
      </header>
      <div className="a01-card-target">
        <span className="a01-tag" title="대상"><SquareTerminal aria-hidden="true" /><span data-field="target">{visibleText(card.target)}</span></span>
        {card.cwd && <span className="a01-tag" title="작업 위치"><Folder aria-hidden="true" /><span data-field="cwd">{visibleText(card.cwd)}</span></span>}
        {card.lastLine === null && <span className="a01-badge" data-state="failed" data-field="lastLine">마지막 줄 없음</span>}
        {typeof card.lastLine === "string" && <code className="a01-tag" title="마지막 줄" data-field="lastLine">{visibleText(card.lastLine)}</code>}
      </div>
      {card.explanation && <p className="a01-command-explanation">
        <span className="a01-tag">모델 작성</span> <span data-field="explanation">{visibleText(card.explanation)}</span></p>}
      {card.steps ? <>
        <ol className="a01-command-steps" aria-label="단계">
          {card.steps.map((step, index) => <li key={index} data-risk={step.risk}>
            {step.op && <span className="a01-step-op">{STEP_OP[step.op]}</span>}
            <code className="a01-command-text" data-field="step">{visibleText(step.text)}</code>
            {step.risk === "danger" && <span className="a01-badge" data-state="failed">위험</span>}
          </li>)}
        </ol>
        <details className="a01-fold">
          <summary>원문</summary>
          <pre className="a01-command-text" data-field="command">{blockText(card.command)}</pre>
        </details>
      </> : <pre className="a01-command-text" data-field="command">{blockText(card.command)}</pre>}
      {card.status === "failed" && card.detail && <p className="a01-inline-alert" data-field="detail">{visibleText(card.detail)}</p>}
      {card.lastLine !== undefined && card.status === "running" && onStop && <div className="a01-card-actions">
        <button type="button" className="ui-button" onClick={onStop}><Square aria-hidden="true" />중지</button>
      </div>}
      {card.status === "pending" && card.verdict === "ask" && onDecideCommand && <div className="a01-card-actions">
        <button type="button" className="ui-button primary" disabled={choice === true} onClick={() => void decideCommand(command, true)}>
          <Play aria-hidden="true" />실행</button>
        <button type="button" className="ui-button" disabled={choice === false} onClick={() => void decideCommand(command, false)}>
          <X aria-hidden="true" />거부</button>
        {card.suggestion && onAllowAlways && choice === undefined && <>
          <code className="a01-tag" data-field="suggestion">{visibleText(card.suggestion)}</code>
          {mcp ? <button type="button" className="ui-button" onClick={() => void allowAlways(command, "all")}>항상 허용</button> : <>
            <button type="button" className="ui-button" onClick={() => void allowAlways(command, "target")}>이 대상에서 항상 허용</button>
            <button type="button" className="ui-button" onClick={() => void allowAlways(command, "all")}>모든 대상에서 항상 허용</button>
          </>}
        </>}
      </div>}
      {!!card.output && <details className="a01-fold">
        <summary>출력</summary>
        {/* Windows 출력의 CRLF는 줄바꿈 하나다. 홀로 있는 CR은 다른 제어 문자처럼 코드로 보인다. */}
        <pre className="a01-execution-output">{blockText(card.output.replace(/\r\n/g, "\n"))}</pre>
      </details>}
    </article>;
  }

  function commandBatch(batch: readonly CommandEntry[]) {
    if (batch[0].card.count < 2) return commandCard(batch[0]);
    const open = batch.some(({ seq, card }) => card.status === "pending" && card.verdict === "ask" && !choices.has(seq) && bulk(card));
    return <section key={`b${batch[0].seq}`} className="a01-card a01-batch" data-kind="batch" aria-label="명령 묶음">
      <header className="a01-card-head">
        <span className="a01-card-command">명령 {batch[0].card.count}개</span>
        {open && onDecideAll && <div className="a01-card-actions">
          <button type="button" className="ui-button primary" onClick={() => void decideCommand(batch[0], true, batch)}>
            <Play aria-hidden="true" />모두 실행</button>
          <button type="button" className="ui-button" onClick={() => void decideCommand(batch[0], false, batch)}>
            <X aria-hidden="true" />모두 거부</button>
        </div>}
      </header>
      {batch.map(commandCard)}
    </section>;
  }

  function item(row: (typeof timeline)[number]) {
    const { entry, proposal, command } = row;
    if ("skill" in row) return <p key={`s${row.seq}`} className="a01-skill">{row.skill}</p>;
    if (command) return commandBatch(command);
    if (proposal) return card(proposal);
    const message = entry!;
    return <div key={`m${message.seq}`} className="a01-msg" data-role={message.message.role} tabIndex={-1}
      onContextMenu={(event) => openMessageMenu(event, message)} onKeyDown={(event) => openMessageMenu(event, message)}>
      {message.message.role === "assistant" && <span className="a01-avatar" aria-hidden="true"><Sparkles /></span>}
      <span className="a01-sr-only">{message.message.role === "user" ? "나" : "AI"}</span>
      <p className="a01-msg-body">{message.message.content}</p>
      {message.message.screen && <details><summary>화면 참조 · {visibleText(message.message.screen.tab)} · {message.message.screen.text.split("\n").length}줄</summary><pre>{blockText(message.message.screen.text)}</pre></details>}
    </div>;
  }

  const empty = timeline.length === 0 && chat.kind !== "sending";
  return <>
    {empty && <div className="a01-empty">
      <span className="a01-empty-mark" aria-hidden="true"><Sparkles /></span>
    </div>}
    <div className="a01-log" role="log" aria-label="대화 기록" hidden={empty}>
      {[...before.map(item), ...(chat.kind === "sending" ? [
        <div key="pending" className="a01-msg" data-role="user" data-pending="true">
          <p className="a01-msg-body">{chat.content}</p>
        </div>,
        ...after.map(item),
      ] : [])]}
      {chat.kind === "sending" && <>
        <div className="a01-msg" data-role="assistant" aria-hidden="true">
          <span className="a01-avatar"><Sparkles /></span>
          <span className="a01-typing"><i /><i /><i /></span>
        </div>
      </>}
    </div>
    <div className="a01-proposals">
      {request.kind === "requesting" && <div className="a01-pending">
        <LoaderCircle className="a01-spin" aria-hidden="true" />
        <span role="status">제안 요청 중</span>
        <button type="button" className="ui-button ghost" ref={cancelButton} onClick={() => {
          keepRequestFocus();
          pending.current?.abort();
          pending.current = null;
          setRequest({ kind: "idle" });
        }}>요청 취소</button>
      </div>}
      {request.kind === "failed" && <p className="a01-inline-alert" role="alert">제안 요청 실패</p>}
      {commandError && <p className="a01-inline-alert" role="alert">{commandError}</p>}
      {offerProposal && <div className="a01-suggestions">
        <button type="button" className="a01-suggestion" ref={proposeButton} disabled={!model}
          aria-disabled={request.kind === "requesting" || undefined} onClick={propose}>
          <Activity aria-hidden="true" />가동 시간 확인
        </button>
      </div>}
    </div>
    {context.element(menuItems)}
  </>;
}

function Execution({ execution, onStopExecution }: Pick<AiPanelProps, "onStopExecution"> & { execution: ExecutionStatus }) {
  const { phase, approvalId } = execution;
  const active = executionActive(phase);
  const stop = phase === "running" && approvalId && onStopExecution ? () => void onStopExecution(approvalId) : undefined;
  // 메뉴를 연 순간의 출력 선택 영역을 기억한다. 항목은 렌더링마다 지금 상태로 다시 만든다.
  const context = useContextMenu<string>();
  const menuItems = (selection: string) => {
    const items: MenuItem[] = [
      { label: "출력 복사", icon: Copy, disabled: !execution.output, onSelect: () => copyText(blockText(execution.output)) },
    ];
    if (selection) items.push({ label: "선택 영역 복사", icon: TextSelect, onSelect: () => copyText(selection) });
    if (stop) items.push({ kind: "separator" }, { label: "중지", icon: Square, onSelect: stop });
    return items;
  };
  const openMenu = (event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>) => {
    const output = event.currentTarget.querySelector<HTMLElement>(".a01-execution-output");
    context.open(event, output ? selectedText(output) : "", "실행 상태 메뉴");
  };
  const step = EXECUTION_STEP[phase];
  const tone = phase === "exited" ? "done" : phase === "failed" ? "error" : phase === "unconfirmed" ? "warning" : "active";
  const StateIcon = active ? LoaderCircle : phase === "exited" ? CircleCheck : CircleAlert;
  return <section className="a01-execution" aria-label="실행 상태" data-tone={tone}
    onContextMenu={openMenu} onKeyDown={openMenu}>
    <div className="a01-exec-head">
      <StateIcon className={active ? "a01-exec-icon a01-spin" : "a01-exec-icon"} aria-hidden="true" />
      <span className="a01-exec-label" role="status">{EXECUTION_LABEL[phase]}</span>
      {stop &&
        <button type="button" className="ui-button danger a01-stop" onClick={stop}>
          <Square aria-hidden="true" />중지
        </button>}
    </div>
    <div className="a01-steps" role="progressbar" aria-label="실행 단계" aria-valuemin={0} aria-valuemax={EXECUTION_STEPS}
      aria-valuenow={active ? step : EXECUTION_STEPS} aria-valuetext={EXECUTION_LABEL[phase]}>
      {Array.from({ length: EXECUTION_STEPS }, (_, index) =>
        <span key={index} data-state={!active || index < step ? "done" : index === step ? "current" : "todo"} />)}
    </div>
    {execution.pairingCode && <div className="a01-pairing">
      <span>연결 코드</span>
      <code>{visibleText(execution.pairingCode)}</code>
    </div>}
    {execution.error && <p className="a01-inline-alert" role="alert">{visibleText(execution.error)}</p>}
    {execution.output && <details className="a01-fold" open>
      <summary>출력</summary>
      <pre className="a01-execution-output">{blockText(execution.output)}</pre>
    </details>}
    <details className="a01-fold">
      <summary>세부 정보</summary>
      <dl className="a01-facts">
        {execution.node && <><dt>대상</dt><dd>{visibleText(execution.node)}</dd></>}
        {execution.sessionId && <><dt>세션</dt><dd>{visibleText(execution.sessionId)}</dd></>}
        {execution.program && <><dt>절대 경로</dt><dd><code>{visibleText(execution.program)}</code></dd></>}
        <dt>인자</dt><dd><code>{execution.args?.length ? execution.args.map(visibleText).join(" ") : "(없음)"}</code></dd>
        <dt>정책</dt><dd>{execution.policy === "allowed" ? "허용된 조회 작업" : "실행 불가"}</dd>
        {execution.jobId && <><dt>작업</dt><dd>{visibleText(execution.jobId)}</dd></>}
      </dl>
    </details>
    {context.element(menuItems)}
  </section>;
}
