import type { ScreenAttachment } from "./screen";
import type { ModelInfo } from "./settingsIpc";

export type ChatMessage = Readonly<{ role: "user" | "assistant"; content: string; screen?: ScreenAttachment }>;
export type ModelOption = {
  providerId: string; model: string; label: string; contextWindow: number; ollama: boolean;
  /** 모델 선택에서 묶는 프로바이더 이름과 카탈로그 정보다. */
  provider?: string; info?: ModelInfo | null;
};
/**
 * `cancelled`는 실행 전 카드가 턴 종료로 실행되지 않았거나(프런트), 실행 중 로컬 명령을 턴 취소로 끝낸 경우(백엔드)다.
 * `unconfirmed`는 실행 중 SSH 명령의 원격 종료를 확인할 수 없는 경우다.
 */
export type CommandStatus = "pending" | "queued" | "running" | "exited" | "failed" | "rejected" | "skipped" | "cancelled" | "unconfirmed";
export type CommandRisk = "normal" | "danger";
/** 앞 단계와 잇는 연산자다. `&&`, `||`, `;`·개행, `|`, `&` 순이다. */
export type CommandOp = "and" | "or" | "then" | "pipe" | "background";
export type CommandStep = Readonly<{ op: CommandOp | null; text: string; risk: CommandRisk }>;
export type CommandCard = Readonly<{
  callId: string; target: string; command: string; cwd: string | null; status: CommandStatus;
  code: number | null; detail: string | null; output: string | null;
  /** `steps`가 `null`이면 분해 불가다. */
  title: string; explanation: string | null; steps: readonly CommandStep[] | null; risk: CommandRisk;
  /** 거짓이면 원격 셸 종류를 몰라 POSIX로 추정해 나눈 것이다. */
  shellKnown: boolean;
  /** 같은 응답의 호출 묶음이다. `index`는 0부터다. `verdict`가 `auto`면 승인 없이 실행한다. */
  batchId: string; index: number; count: number; verdict: "auto" | "ask";
  /** **항상 허용** 제안 패턴(`run:명령 하위명령 *`)이다. 없으면 버튼을 그리지 않는다. */
  suggestion: string | null;
  /** 원격(SSH·MCP) 카드다. 실행 중에 끝난 턴에서 종료를 확인할 수 없다. */
  remote?: boolean;
  /** 메인 모드 카드의 대상 탭 화면 마지막 줄이다. 있으면 메인 모드 카드이고, `null`은 화면을 읽지 못한 것이다. */
  lastLine?: string | null;
}>;
export type AgentEvent = { kind: "usage"; used: number; window: number } | { kind: "compacted"; before: number; after: number } | { kind: "compactFailed"; message: string }
  | { kind: "saveFailed"; message: string }
  | { kind: "screenRequest"; requestId: number; sessionId?: string } | ({ kind: "command" } & CommandCard)
  /** 스킬 도구가 읽은 스킬 이름과 스킬 폴더 기준 경로다. 본문은 오지 않는다. */
  | { kind: "skillRead"; name: string; path: string | null };
/** `resume`은 저장한 대화의 UUID다. 슬롯의 첫 요청에서 백엔드가 그 대화를 복원한다. */
export type AgentRequest = { conversationId: number; requestId: number; providerId: string | null; model: string; resume?: string };
/** 메인 모드의 대상 터미널 탭이다. `profileId`는 저장 대상 ID다. */
export type MainTab = Readonly<{ sessionId: string; name: string; kind: "local" | "ssh" | "ssm"; profileId: string | null }>;
export type ExecutionPlace = "side" | "main";
export type ChatRequest = AgentRequest & { text: string; screen?: ScreenAttachment; terminal?: MainTab };
/** `~/.zxt/settings.json`의 `permissions.mode`다. 판정은 Rust가 결정 시점에 이 값을 읽어 한다. */
export type PermissionMode = "ask" | "readAuto" | "fullAuto";
export const PERMISSION_MODES: Record<PermissionMode, string> = { ask: "확인", readAuto: "읽기 자동", fullAuto: "전체 자동" };
/** 저장한 대화다. `updated`는 유닉스 밀리초다. */
export type ConversationSummary = Readonly<{ id: string; title: string; model: string; updated: number }>;
export type SavedConversation = Readonly<{ id: string; title: string;
  items: readonly ({ kind: "message"; role: "user" | "assistant"; content: string } | { kind: "card"; card: { kind: "command" } & CommandCard })[] }>;
export type ConversationStore = Readonly<{
  list: () => Promise<readonly ConversationSummary[]>;
  open: (id: string) => Promise<SavedConversation>;
  remove: (id: string) => Promise<void>;
}>;
export type ChatReply =
  | Readonly<{ kind: "reply"; content: string }>
  | Readonly<{ kind: "error"; message: string }>;

export type TargetRef = Readonly<{ targetId: string; generation: string }>;
export type ProposalTarget = TargetRef & Readonly<{ label: string }>;
export type ProposalRequest = Readonly<{ target: TargetRef; model: string; operation: "uptime" }>;
export type Proposal = Readonly<{
  id: string; target: TargetRef; node: string; ssm?: Readonly<{ profile: string; region: string }>;
}> & (
    | Readonly<{ kind: "reviewable"; displayCommand: "uptime"; interpretation: string }>
    | Readonly<{ kind: "blocked" | "unregistered" }>
  );
export type ProposalDecision = Readonly<{ proposalId: string; decision: "approve" | "reject" | "cancel" }>;
export type RecordedDecision = "approved" | "rejected" | "cancelled";
export type DecisionRecord = Readonly<{ proposal: Proposal; decision: RecordedDecision }>;

export type ExecutionPhase =
  | "starting" | "pairing" | "waitingClaim" | "awaitingStart" | "running"
  | "stopRequested" | "exited" | "unconfirmed" | "failed";

export type ExecutionApproval = Readonly<{
  approvalId: string;
  proposalId: string;
  taskId: "uptime";
  sessionId: string;
  selectionId: string;
  node: string;
  account: string;
  program: string;
  args: readonly string[];
  policy: "allowed";
  expiresInMs: number;
}>;

export function executionActive(phase: ExecutionPhase) {
  return phase === "starting" || phase === "pairing" || phase === "waitingClaim"
    || phase === "awaitingStart" || phase === "running" || phase === "stopRequested";
}

export type ExecutionStatus = Readonly<{
  proposalId: string;
  approvalId?: string;
  jobId?: string;
  taskId?: "uptime";
  sessionId?: string;
  selectionId?: string;
  node?: string;
  account?: string;
  program?: string;
  args?: readonly string[];
  policy?: "allowed";
  phase: ExecutionPhase;
  output: string;
  pairingCode?: string;
  code?: number;
  error?: string;
}>;

// Rust resolves targets and revalidates the recorded proposal by ID; a decision is not an execution request.
export type AiPanelProps = Readonly<{
  models: readonly string[];
  modelOptions?: ReadonlyMap<string, ModelOption>;
  defaultModel?: string;
  retiredConversationId?: number;
  onChooseModel?: (key: string) => void;
  /** `sessionId`가 있으면 그 터미널 탭, 없으면 활성 탭 화면이다. */
  readScreen?: (maxBytes: number, sessionId?: string) => ScreenAttachment | null;
  /** 메인 모드 대상이 될 수 있는 열린 터미널 탭과 포커스 탭의 세션 ID다. */
  terminalTabs?: readonly MainTab[];
  focusedSession?: string | null;
  place?: ExecutionPlace;
  onPlace?: (place: ExecutionPlace) => void;
  targets: readonly ProposalTarget[];
  proposals: readonly Proposal[];
  history?: readonly DecisionRecord[];
  policyVersion?: number;
  onReadDecision?: (proposalId: string) => Promise<RecordedDecision | undefined>;
  onSelectTarget?: (target: TargetRef | null) => void;
  modelError?: string;
  targetError?: string;
  onRefresh?: () => void;
  onOpenCliReview?: () => void;
  policy?: Readonly<{ blocked: boolean; saving: boolean; onChange: (blocked: boolean) => void }>;
  onSendChat: (request: ChatRequest, onEvent: (event: AgentEvent) => void) => Promise<ChatReply>;
  onCompact?: (request: AgentRequest, onEvent: (event: AgentEvent) => void) => Promise<void>;
  onCancel?: (conversationId: number, requestId: number) => Promise<void>;
  onReset?: (conversationId: number) => Promise<void>;
  conversations?: ConversationStore;
  onDecideCommand?: (conversationId: number, callId: string, allow: boolean) => Promise<void>;
  /** 묶음에서 화면에 보이고 아직 정하지 않은 항목(`callIds`)을 한 번에 정한다. */
  onDecideAll?: (conversationId: number, batchId: string, callIds: readonly string[], allow: boolean) => Promise<void>;
  /** 대기 중인 호출의 제안 패턴을 `permissions.allow`에 더하고 실행한다. 패턴은 Rust가 정한다. */
  onAllowAlways?: (conversationId: number, callId: string, scope: "target" | "all") => Promise<void>;
  permissionMode?: PermissionMode;
  onPermissionMode?: (mode: PermissionMode) => void;
  onScreen?: (conversationId: number, requestId: number, screen: ScreenAttachment | null) => Promise<void>;
  onRequestProposal: (request: ProposalRequest, signal: AbortSignal) => Promise<Proposal>;
  onDecideProposal: (decision: ProposalDecision) => Promise<RecordedDecision>;
  execution?: ExecutionStatus;
  onExecuteProposal?: (proposalId: string, taskId: "uptime") => Promise<void>;
  onStopExecution?: (approvalId: string) => Promise<void>;
}>;
