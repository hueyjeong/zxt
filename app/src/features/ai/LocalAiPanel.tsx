import { Channel, invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { AiPanel } from "./AiPanel";
import { executionActive, type AgentEvent, type AiPanelProps, type DecisionRecord, type ExecutionApproval, type ExecutionStatus, type ModelOption, type Proposal, type ProposalTarget, type RecordedDecision, type TargetRef, type PermissionMode } from "./contracts";
import { settingsIpc } from "./settingsIpc";
import { section, updateSettings, useSettings } from "../settings/settings";
import type { SessionSelectionProps, SessionSelectionSnapshot } from "./SessionSelection";

function channel(receive: (event: AgentEvent) => void) {
  const events = new Channel<AgentEvent>();
  events.onmessage = receive;
  return events;
}

const sendChat: AiPanelProps["onSendChat"] = async (request, receive) => {
  const content = await invoke<string>("ai_agent_send", { ...request, onEvent: channel(receive) });
  return { kind: "reply", content };
};
const compact: NonNullable<AiPanelProps["onCompact"]> = (request, receive) => invoke("ai_agent_compact", { ...request, onEvent: channel(receive) });
const cancel: NonNullable<AiPanelProps["onCancel"]> = (conversationId, requestId) => invoke("ai_agent_cancel", { conversationId, requestId });
const reset: NonNullable<AiPanelProps["onReset"]> = (conversationId) => invoke("ai_agent_reset", { conversationId });
const conversations: NonNullable<AiPanelProps["conversations"]> = {
  list: () => invoke("ai_conversations_list"),
  open: (id) => invoke("ai_conversation_open", { id }),
  remove: (id) => invoke("ai_conversation_delete", { id }),
};
const decideCommand: NonNullable<AiPanelProps["onDecideCommand"]> = (conversationId, callId, allow) => invoke("ai_agent_decide", { conversationId, callId, allow });
const decideAll: NonNullable<AiPanelProps["onDecideAll"]> = (conversationId, batchId, callIds, allow) => invoke("ai_agent_decide_all", { conversationId, batchId, callIds, allow });
const allowAlways: NonNullable<AiPanelProps["onAllowAlways"]> = (conversationId, callId, scope) => invoke("ai_agent_allow", { conversationId, callId, scope });
const screen: NonNullable<AiPanelProps["onScreen"]> = (conversationId, requestId, screen) => invoke("ai_agent_screen", { conversationId, requestId, screen });

let nextRequestId = 0;

const sessionActions: SessionSelectionProps["actions"] = {
  select: (id) => invoke("ai_session_select", { id }),
  confirm: (id, selectionId) => invoke("ai_session_confirm", { id, selectionId }),
  clear: (selectionId) => invoke("ai_session_clear", { selectionId }),
};

export function LocalAiPanel({ profilesVersion, sessionCandidates, focused = false, readScreen, terminalTabs, focusedSession }: {
  readScreen?: AiPanelProps["readScreen"];
  terminalTabs?: AiPanelProps["terminalTabs"];
  focusedSession?: string | null;
  profilesVersion: number;
  sessionCandidates?: SessionSelectionProps["candidates"];
  focused?: boolean;
}) {
  const raw = useSettings();
  const permissions = section(raw, "permissions");
  const place = section(raw, "ai").place === "main" ? "main" : "side";
  const setPlace = (place: "side" | "main") => void updateSettings({ ai: { place } }).then(() => setSettingsError(""), (error) => setSettingsError(String(error)));
  const mode: PermissionMode = permissions.mode === "readAuto" || permissions.mode === "fullAuto" ? permissions.mode : "ask";
  const [models, setModels] = useState<readonly string[]>([]);
  const [options, setOptions] = useState(new Map<string, ModelOption>());
  const [defaultModel, setDefaultModel] = useState<string>();
  const [retiredConversationId, setRetiredConversationId] = useState<number>();
  const [settingsError, setSettingsError] = useState("");
  // 저장에 실패하면 칩은 설정 값(이전 모드)을 그대로 보이고 실제 오류를 표시한다.
  const setMode = (mode: PermissionMode) => void updateSettings({ permissions: { mode } }).then(() => setSettingsError(""), (error) => setSettingsError(String(error)));
  const [history, setHistory] = useState<readonly DecisionRecord[]>([]);
  const [policyVersion, setPolicyVersion] = useState(0);
  const historyRequest = useRef(0);
  const [targets, setTargets] = useState<readonly ProposalTarget[]>([]);
  const [modelError, setModelError] = useState("");
  const [targetError, setTargetError] = useState("");
  const [retry, setRetry] = useState(0);
  const [blocked, setBlocked] = useState<boolean>();
  const [savingPolicy, setSavingPolicy] = useState(false);
  const [policyError, setPolicyError] = useState("");
  const policyPending = useRef(false);
  const [cliCard, setCliCard] = useState<Proposal>();
  const [execution, setExecution] = useState<ExecutionStatus>();
  const opening = useRef(false);
  const selection = useRef<Promise<boolean>>(Promise.resolve(false));

  useEffect(() => {
    let current = true;
    void invoke<boolean>("ai_policy", {}).then((value) => {
      if (current) setBlocked(value);
    }, (error: unknown) => {
      if (current) setPolicyError(String(error));
    });
    return () => { current = false; };
  }, []);

  useEffect(() => {
    let current = true;
    void settingsIpc.load().then(({ providers, selected, retiredConversationId }) => {
      if (!current) return;
      setRetiredConversationId(retiredConversationId);
      const next = new Map<string, ModelOption>();
      for (const provider of providers) for (const model of provider.models) {
        next.set(JSON.stringify([provider.id, model.id]), { providerId: provider.id, model: model.id, contextWindow: model.contextWindow,
          label: `${provider.name} · ${model.id}`, ollama: provider.kind === "ollama", provider: provider.name, info: model.info });
      }
      setOptions(next);
      setDefaultModel(selected ? JSON.stringify([selected.providerId, selected.model]) : undefined);
      setSettingsError("");
    }).catch((error) => { if (current) { setSettingsError(String(error)); setOptions(new Map()); setDefaultModel(undefined); } });
    return () => { current = false; };
  }, [profilesVersion, retry]);

  useEffect(() => {
    let current = true;
    setModelError("");
    void invoke<string[]>("ai_models", {}).then((value) => {
      if (current) setModels(value);
    }, (error: unknown) => {
      if (current) {
        setModels([]);
        setModelError(String(error));
      }
    });
    return () => { current = false; };
  }, [retry]);

  useEffect(() => {
    let current = true;
    setTargetError("");
    void invoke<ProposalTarget[]>("ai_targets", {}).then((value) => {
      if (current) setTargets(value);
    }, (error: unknown) => {
      if (current) {
        setTargets([]);
        setTargetError(String(error));
      }
    });
    return () => { current = false; };
  }, [profilesVersion, retry]);

  async function readHistory() {
    const version = ++historyRequest.current;
    const records = await invoke<DecisionRecord[]>("ai_decisions", {});
    if (version === historyRequest.current) setHistory(records);
    return records;
  }

  useEffect(() => {
    void readHistory().catch(console.error);
    return () => { historyRequest.current++; };
  }, []);

  const activePhase = execution?.phase;
  useEffect(() => {
    if (!activePhase || !executionActive(activePhase)) return;
    let current = true;
    const timer = window.setInterval(() => {
      void invoke<ExecutionStatus | null>("ai_exec_status", {}).then((next) => {
        if (current && next) setExecution(next);
      }, () => {});
    }, 500);
    return () => { current = false; window.clearInterval(timer); };
  }, [activePhase]);

  async function readDecision(proposalId: string) {
    const records = await readHistory();
    return records.find(({ proposal }) => proposal.id === proposalId)?.decision;
  }

  const decide: AiPanelProps["onDecideProposal"] = async (request) => {
    try {
      const result = await invoke<RecordedDecision>("ai_decide", request);
      void readHistory().catch(console.error);
      return result;
    } catch (error) {
      const existing = await readDecision(request.proposalId);
      if (existing) return existing;
      throw error;
    }
  };

  function select(target: TargetRef | null) {
    setCliCard(undefined);
    void readHistory().catch(console.error);
    setTargetError("");
    const next = selection.current.then(() => invoke<boolean>("ai_select", { target })).catch((error: unknown) => {
      if (selection.current === next) setTargetError(String(error));
      return false;
    });
    selection.current = next;
    void next.then((accepted) => {
      if (target && !accepted && selection.current === next) {
        setTargetError("선택한 조회 대상이 바뀌었습니다");
      }
    });
  }

  const propose: AiPanelProps["onRequestProposal"] = async (request, signal) => {
    const selected = selection.current;
    if (!await selected || selection.current !== selected) throw new Error("조회 대상을 다시 선택하세요");
    signal.throwIfAborted();
    const requestId = ++nextRequestId;
    const cancel = () => { void invoke("ai_cancel_proposal", { requestId }).catch(console.error); };
    signal.addEventListener("abort", cancel, { once: true });
    try {
      return await invoke<Proposal>("ai_propose", { ...request, requestId });
    } finally {
      signal.removeEventListener("abort", cancel);
    }
  };

  async function openCliReview() {
    if (opening.current) return;
    opening.current = true;
    const selected = selection.current;
    setTargetError("");
    try {
      if (!await selected || selection.current !== selected) return;
      const card = await invoke<Proposal | null>("ai_cli_review", {});
      if (selection.current !== selected) return;
      if (card) setCliCard(card);
      else setTargetError("접수된 CLI 제안이 없습니다");
    } catch (error) {
      if (selection.current === selected) setTargetError(String(error));
    } finally {
      opening.current = false;
    }
  }

  async function updatePolicy(next: boolean) {
    if (policyPending.current) return;
    policyPending.current = true;
    setSavingPolicy(true);
    setPolicyError("");
    try {
      await invoke("ai_set_policy", { blocked: next });
      setBlocked(next);
      setCliCard(undefined);
      setPolicyVersion((value) => value + 1);
      void readHistory().catch(console.error);
    } catch (error) {
      setPolicyError(String(error));
    } finally {
      setSavingPolicy(false);
      policyPending.current = false;
    }
  }

  async function executeProposal(proposalId: string, taskId: "uptime") {
    try {
      const snapshot = await invoke<SessionSelectionSnapshot | null>("ai_session_selection", {});
      if (!snapshot?.confirmed) throw new Error("AI 작업 세션을 선택하고 연결을 확인하세요");
      const approval = await invoke<ExecutionApproval>("ai_exec_approve", {
        proposalId, taskId, sessionId: snapshot.id, selectionId: snapshot.selectionId,
      });
      setExecution(await invoke<ExecutionStatus>("ai_exec_start", {
        sessionId: snapshot.id, generation: snapshot.selectionId, approvalId: approval.approvalId, taskId,
      }));
    } catch (error) {
      setExecution({ proposalId, phase: "failed", output: "", error: String(error) });
    }
  }

  async function stopExecution(approvalId: string) {
    try {
      setExecution(await invoke<ExecutionStatus>("ai_exec_stop", { approvalId }));
    } catch (error) {
      setExecution((current) => current && { ...current, error: String(error) });
    }
  }

  return <AiPanel models={[...models, ...options.keys()]} modelOptions={options} defaultModel={defaultModel} readScreen={readScreen}
    retiredConversationId={retiredConversationId} conversations={conversations}
    onChooseModel={(key) => {
      const option = options.get(key);
      void settingsIpc.selectModel(option ? { providerId: option.providerId, model: option.model } : null).catch((error) => setSettingsError(String(error)));
    }}
    targets={targets} proposals={cliCard ? [cliCard] : []} onSelectTarget={select}
    history={history} policyVersion={policyVersion} onReadDecision={readDecision}
    onOpenCliReview={openCliReview}
    sessionSelection={sessionCandidates && { candidates: sessionCandidates, visible: !focused, actions: sessionActions }}
    policy={blocked === undefined ? undefined : { blocked, saving: savingPolicy, onChange: (next) => void updatePolicy(next) }}
    policyStatus={policyError ? <p role="alert">{policyError}</p> : savingPolicy ? <p role="status">설정 저장 중</p> : undefined}
    modelError={[options.size ? "" : modelError, settingsError].filter(Boolean).join(" · ")} targetError={targetError} onRefresh={() => setRetry((value) => value + 1)}
    execution={execution} onExecuteProposal={executeProposal} onStopExecution={stopExecution}
    onSendChat={sendChat} onCompact={compact} onCancel={cancel} onReset={reset} onDecideCommand={decideCommand} onDecideAll={decideAll} onAllowAlways={allowAlways} permissionMode={mode} onPermissionMode={setMode} place={place} onPlace={setPlace} terminalTabs={terminalTabs} focusedSession={focusedSession} onScreen={screen} onRequestProposal={propose} onDecideProposal={decide} />;
}
