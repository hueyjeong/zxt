import { invoke } from "@tauri-apps/api/core";
import type { ConnectionRequest, ConnectionTestDraft, ConnectionTestRun, LocalConnectionActions, SavedTarget, TargetDraft } from "./profiles";

export type { SavedTarget, TargetDraft } from "./profiles";

type SavedEntry<T> = Readonly<{ revision: number; profile: T }>;
// parentId가 없으면 최상위 그룹, groupId가 없으면 그룹 없는 최상위 세션이다.
/** 서버 키를 다시 받은 결과다. 핀이 없어 등록했으면 registered, 같으면 unchanged, 교체했으면 replaced다. */
export type SshHostTrust = Readonly<{ fingerprint: string; status: "registered" | "unchanged" | "replaced" }>;

/** 고를 SSH 키 파일의 종류다. public은 `.pub` 파일만, private은 모든 파일을 보여 준다. */
export type KeyKind = "public" | "private";

export type ConnectionCapabilities = Readonly<{ storedAuth: boolean; savedPassword?: boolean }>;
/** 저장 비밀번호 항목이 묶이는 대상 ID와 접속 신원이다. 비밀번호는 Rust 네이티브 창에서만 받는다. */
export type PasswordIdentity = Readonly<{ targetId: string; host: string; port: number; account: string }>;
export type VaultItem = Readonly<{ id: string; name: string; username: string | null }>;
/** Rust `vault.rs`의 `Provider`다. */
export type VaultProvider = "bitwarden" | "1password";
export type PasswordState = Readonly<{ passwordSaved: boolean }>;
export type PasswordActions = Readonly<{
  passwordState(identity: PasswordIdentity): Promise<PasswordState>;
  /** 네이티브 입력 창을 띄운다. 취소하면 현재 상태를 돌려준다. */
  setPassword(identity: PasswordIdentity): Promise<PasswordState>;
  deletePassword(identity: PasswordIdentity): Promise<PasswordState>;
  /** 금고 명령이다. 마스터 비밀번호와 항목 비밀번호는 Rust 네이티브 창과 OS 저장소에만 있다. */
  vaultSearch?(query: string, provider: VaultProvider): Promise<readonly VaultItem[]>;
  /** 확인 창에서 저장하면 true, 취소하면 false다. `close`면 끝난 뒤 금고를 잠근다. */
  vaultImport?(identity: PasswordIdentity, itemId: string, close: boolean): Promise<boolean>;
  vaultClose?(): Promise<null>;
}>;

export type SavedGroup = Readonly<{ id: string; displayName: string; parentId?: string }>;
export type SavedConnections = Readonly<{
  version: 2;
  groups: readonly SavedEntry<SavedGroup>[];
  targets: readonly SavedEntry<SavedTarget>[];
}>;

export type GroupDraft = Readonly<{ version: 2; revision: number | null; group: SavedGroup }>;
// 하위 포함 그룹 삭제에서 클라이언트가 본 하위 그룹과 세션이다. 저장본과 정확히 같아야 지운다.
export type ExpectedEntry = Readonly<{ kind: "group" | "target"; id: string; revision: number }>;
export type ConnectionEditError =
  | Readonly<{ kind: "invalid"; field: string }>
  | Readonly<{ kind: "conflict" }>
  | Readonly<{ kind: "referenced"; targets: readonly string[] }>
  | Readonly<{ kind: "failed"; message: string }>;

type WaitReply = ConnectionTestRun & Readonly<{ sessionId: string | null }>;
type Execution = {
  started: Promise<ConnectionTestRun>;
  cancelled: boolean;
  cancellation?: Promise<void>;
};

export function createLocalConnectionIpc(): LocalConnectionActions & PasswordActions & {
  load(): Promise<SavedConnections>;
  registerSavedSshHost(targetId: string): Promise<null>;
  trustSavedSshHost(targetId: string): Promise<SshHostTrust>;
  capabilities(): Promise<ConnectionCapabilities>;
  /** 키 파일 선택창을 열어 고른 경로를 돌려준다. 취소하면 null이고, 잘못된 경로는 ConnectionEditError로 거부한다. */
  pickKeyFile(kind: KeyKind): Promise<string | null>;
  saveGroup(draft: GroupDraft): Promise<{ revision: number }>;
  deleteGroup(id: string, revision: number, expected: readonly ExpectedEntry[]): Promise<null>;
  deleteTarget(id: string, revision: number): Promise<null>;
  saveTarget(draft: TargetDraft): Promise<{ revision: number }>;
} {
  const attempts = new WeakMap<ConnectionTestDraft, Execution>();
  const tested = new WeakMap<ConnectionTestRun, { attempt: ConnectionTestDraft; execution: Execution }>();

  return {
    load: () => invoke<SavedConnections>("connections_load", {}),
    registerSavedSshHost: (targetId) => invoke<null>("register_saved_ssh_host", { targetId }),
    trustSavedSshHost: (targetId) => invoke<SshHostTrust>("trust_saved_ssh_host", { targetId }),
    capabilities: () => invoke<ConnectionCapabilities>("connection_capabilities", {}),
    pickKeyFile: (kind) => invoke<string | null>("connection_pick_key_file", { kind }),
    // 아래 비밀번호 명령은 접속 신원만 보내고 저장 상태만 받는다. 실패하면 ConnectionEditError로 거부한다.
    passwordState: (identity) => invoke<PasswordState>("connection_password_state", identity),
    setPassword: (identity) => invoke<PasswordState>("connection_password_set", identity),
    deletePassword: (identity) => invoke<PasswordState>("connection_password_delete", identity),
    vaultSearch: (query, provider) => invoke<readonly VaultItem[]>("vault_search", { query, provider }),
    vaultImport: (identity, itemId, close) => invoke<boolean>("vault_import", { ...identity, itemId, close }),
    vaultClose: () => invoke<null>("vault_close", {}),
    // 아래 편집 명령은 실패하면 ConnectionEditError로 거부한다.
    saveGroup: (draft) => invoke<{ revision: number }>("connection_group_save", { draft }),
    deleteGroup: (id, revision, expected) => invoke<null>("connection_group_delete", { id, revision, expected }),
    deleteTarget: (id, revision) => invoke<null>("connection_target_delete", { id, revision }),
    saveTarget: (draft) => invoke<{ revision: number }>("connection_target_save", { draft }),
    async test(attempt, interactive) {
      // 시작은 초안 검증 실패를 ConnectionEditError의 invalid로, 그 밖의 실패를 문자열로 거부한다.
      const started = invoke<ConnectionTestRun>("connection_test_start", attempt);
      const execution: Execution = { started, cancelled: false };
      attempts.set(attempt, execution);
      const { draftId, draftVersion, runId } = await started;
      if (execution.cancelled) throw new Error("연결 테스트가 취소되었습니다");
      if (draftId !== attempt.draftId || draftVersion !== attempt.draftVersion || typeof runId !== "string" || !runId) {
        throw new Error("시험 시작 응답이 현재 초안과 일치하지 않습니다");
      }
      const run = { draftId, draftVersion, runId };
      if (attempt.draft.target.defaultMethod === "ssh") {
        if (!interactive) throw new Error("SSH 시험 터미널이 필요합니다");
        interactive(run);
      }
      const reply = await invoke<WaitReply>("connection_test_wait", { run });
      if (execution.cancelled || attempts.get(attempt) !== execution) throw new Error("연결 테스트가 취소되었습니다");
      const validSession = attempt.draft.target.defaultMethod === "s3" ? reply.sessionId === null
        : typeof reply.sessionId === "string" && !!reply.sessionId;
      if (reply.runId !== runId || reply.draftId !== draftId || reply.draftVersion !== draftVersion || !validSession) {
        throw new Error("시험 결과가 요청한 실행과 일치하지 않습니다");
      }
      tested.set(run, { attempt, execution });
      return run;
    },
    async cancelTest(attempt) {
      const execution = attempts.get(attempt);
      if (!execution) return;
      execution.cancelled = true;
      execution.cancellation ??= execution.started.then(async ({ draftId, draftVersion, runId }) => {
        const exact = attempt.draft.target.defaultMethod !== "local";
        if (typeof runId !== "string" || !runId || (exact && (draftId !== attempt.draftId || draftVersion !== attempt.draftVersion))) {
          if (exact) throw new Error("종료 확인 불가");
          return;
        }
        const result = await invoke<unknown>("connection_test_cancel", { run: { draftId, draftVersion, runId } });
        if (exact && result !== null) throw new Error("종료 확인 불가");
      }, () => { /* 시작이 거절되면 회수할 실행이 없다. */ });
      try {
        await execution.cancellation;
        attempts.delete(attempt);
      } catch (error) {
        delete execution.cancellation;
        throw error;
      }
    },
    async save(request: ConnectionRequest) {
      const success = tested.get(request.run);
      // 시험하지 않은 초안은 saveTarget으로 저장한다. 티켓 저장은 같은 초안의 성공한 시험만 받는다.
      if (!success || success.execution.cancelled || success.attempt.draft !== request.draft ||
        attempts.get(success.attempt) !== success.execution) {
        throw new Error("현재 초안의 연결 테스트 성공이 필요합니다");
      }
      // 실패하면 ConnectionEditError로 거부한다.
      await invoke<null>("connection_save", { request });
      tested.delete(request.run);
      attempts.delete(success.attempt);
    },
  };
}
