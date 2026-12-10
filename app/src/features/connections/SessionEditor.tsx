import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type FormEvent, type KeyboardEvent } from "react";
import { X } from "lucide-react";
import type { ConnectionCapabilities, KeyKind, PasswordActions, PasswordIdentity, SavedConnections } from "./connectionIpc";
import { SsmSelectionView } from "../ssm/SsmSelectionView";
import { useSsmSelection } from "../ssm/ssm";
import { createSsmDiscovery } from "../ssm/ssmDiscovery";
import { TerminalView } from "../terminal/TerminalView";
import { sshTestIpc } from "../terminal/session";
import { IconButton, ProtocolIcon } from "../ui/controls";
import type { ConnectionMethod } from "./profiles";
import {
  createSessionEditor, DELETED_TEXT, identityKey, keptPassword, passwordIdentity, shownError, shownFields, testSupported, validate,
  type EditorActions, type EditorRequest,
} from "./sessionEditorState";
import { groupOptions } from "./groupTree";
import { Field } from "./fields/Field";
import { DesktopFields } from "./fields/DesktopFields";
import { LocalFields } from "./fields/LocalFields";
import { S3Fields } from "./fields/S3Fields";
import { SshFields } from "./fields/SshFields";
import { ProfileAppearance, ProfileShell } from "../settings/ProfileAppearance";
import "./editor.css";

export type SessionEditorProps = EditorActions & Readonly<{
  request: EditorRequest;
  groups: SavedConnections["groups"];
  // RDP·VNC의 "SSH 세션" 후보를 고를 저장된 세션이다.
  targets?: SavedConnections["targets"];
  // 저장 암호 인증 가용 여부를 창을 열 때 확인한다.
  capabilities?: () => Promise<ConnectionCapabilities>;
  // SSH 키 파일 경로 입력 옆의 찾아보기가 쓴다. 없으면 단추를 두지 않는다.
  pickKeyFile?: (kind: KeyKind) => Promise<string | null>;
  // 저장 비밀번호의 상태 조회·설정·삭제다. 없으면 상태 줄을 두지 않는다.
  password?: PasswordActions;
}>;

const methods: readonly (readonly [ConnectionMethod, string])[] = [
  ["local", "로컬"], ["ssh", "SSH"], ["ssm", "AWS SSM"], ["s3", "S3"], ["rdp", "RDP"], ["vnc", "VNC"],
];
const discovery = createSsmDiscovery();

function MethodTiles({ value, disabled, onSelect }: Readonly<{ value: ConnectionMethod; disabled: boolean; onSelect(method: ConnectionMethod): void }>) {
  const group = useRef<HTMLDivElement>(null);
  function move(event: KeyboardEvent<HTMLDivElement>) {
    const index = methods.findIndex(([method]) => method === value);
    const next = event.key === "ArrowRight" || event.key === "ArrowDown" ? (index + 1) % methods.length
      : event.key === "ArrowLeft" || event.key === "ArrowUp" ? (index - 1 + methods.length) % methods.length
        : event.key === "Home" ? 0 : event.key === "End" ? methods.length - 1 : -1;
    if (next < 0 || disabled) return;
    event.preventDefault();
    onSelect(methods[next][0]);
    group.current?.querySelectorAll<HTMLButtonElement>('[role="radio"]')[next]?.focus();
  }
  return <div ref={group} className="method-tiles" role="radiogroup" aria-label="접속 방식" onKeyDown={move}>
    {methods.map(([method, label]) => <button key={method} type="button" role="radio" className="method-tile" value={method}
      aria-checked={value === method} tabIndex={value === method ? 0 : -1} disabled={disabled}
      onClick={() => onSelect(method)}>
      <ProtocolIcon kind={method} />
      <span>{label}</span>
    </button>)}
  </div>;
}

export function SessionEditor(props: SessionEditorProps) {
  const latest = useRef(props);
  const [storedAuth, setStoredAuth] = useState(false);
  const [savedPassword, setSavedPassword] = useState(false);
  const storedAuthRef = useRef(false);
  useEffect(() => {
    let active = true;
    props.capabilities?.().then(value => {
      if (!active) return;
      storedAuthRef.current = value.storedAuth === true;
      setStoredAuth(storedAuthRef.current);
      setSavedPassword(value.savedPassword === true);
    }, () => { /* 확인하지 못하면 저장 암호를 막는다. */ });
    return () => { active = false; };
  }, [props.capabilities]);
  useLayoutEffect(() => { latest.current = props; });
  // 이 창에서 비밀번호를 설정한 접속 신원이다. 닫을 때 남기지 않을 신원의 항목을 지운다.
  const setPasswords = useRef(new Map<string, PasswordIdentity>());
  const initial = props.request.target;
  const savedIdentity = useMemo(() => initial?.defaultMethod === "ssh" && initial.ssh.auth.kind === "savedPassword"
    ? passwordIdentity(initial.id, { ...initial.ssh, port: String(initial.ssh.port) }) ?? undefined : undefined, [initial]);
  const [editor] = useState(() => createSessionEditor(props.request, {
    test: (...args) => latest.current.test(...args),
    cancelTest: attempt => latest.current.cancelTest(attempt),
    save: request => latest.current.save(request),
    saveTarget: draft => latest.current.saveTarget(draft),
    onClose: result => {
      const kept = keptPassword(result.kind === "saved" ? editor.getSnapshot().draft : props.request.target);
      for (const [key, identity] of setPasswords.current) {
        if (key !== kept) void latest.current.password?.deletePassword(identity).catch(() => { /* 지우지 못한 항목은 다음 설정이 바꾼다. */ });
      }
      latest.current.onClose(result);
    },
    latestRevision: props.latestRevision && (id => latest.current.latestRevision!(id)),
  }, { storedAuth: () => storedAuthRef.current }));
  const state = useSyncExternalStore(editor.subscribe, editor.getSnapshot);
  const { draft, status, remoteCleanup } = state;
  const errors = useMemo(() => validate(draft, storedAuth), [draft, storedAuth]);
  const error = (field: string) => shownError(state, errors, field);
  const desktop = draft.defaultMethod === "rdp" ? draft.rdp : draft.defaultMethod === "vnc" ? draft.vnc : null;
  const closingState = status.kind === "closing" || status.kind === "closed" || status.kind === "closeFailed";
  const useSsm = draft.defaultMethod === "ssm" || (draft.defaultMethod === "ssh" && draft.ssh.transport.kind === "ssm")
    || desktop?.route.kind === "ssm";
  const ssm = useSsmSelection(discovery, useSsm && !closingState, editor.invalidateSsmSelection);
  const selection = ssm.selection;
  const { profile: ssmProfile, region: ssmRegion, instanceId: ssmInstance } = selection ?? {};
  const ssmName = ssm.step.kind === "nodes-ready" ? ssm.step.nodes.find(node => node.instanceId === ssmInstance)?.name : undefined;
  const savedRegions = useMemo(() => (props.targets ?? []).flatMap(({ profile: target }) => {
    const route = target.defaultMethod === "ssm" ? { kind: "ssm" as const, ...target.ssm } : target.defaultMethod === "ssh" ? target.ssh.transport
      : target.defaultMethod === "rdp" ? target.rdp.route : target.defaultMethod === "vnc" ? target.vnc.route : undefined;
    return route?.kind === "ssm" ? [route.region] : [];
  }), [props.targets]);
  const sshTransport = draft.defaultMethod === "ssh" ? draft.ssh.transport.kind : undefined;
  const desktopRoute = desktop?.route.kind;
  // 선택 객체는 렌더마다 새로 만들어지므로 값으로 비교한다. 방식이나 경로를 바꾸면 화면의 선택을 새 초안에 다시 넣는다.
  useEffect(() => {
    if (ssmProfile && ssmRegion && ssmInstance) editor.selectSsm({ profile: ssmProfile, region: ssmRegion, instanceId: ssmInstance }, ssmName);
  }, [editor, ssmProfile, ssmRegion, ssmInstance, ssmName, draft.defaultMethod, sshTransport, desktopRoute]);
  const dialog = useRef<HTMLDialogElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    const modal = dialog.current;
    modal?.showModal();
    nameInput.current?.focus();
    return () => modal?.close();
  }, []);
  useLayoutEffect(() => editor.abandon, [editor]);
  const sshRun = status.kind === "testing" ? status.sshRun : undefined;
  const sshAttempt = status.kind === "testing" ? status.attempt : undefined;
  const sshIpc = useMemo(() => sshRun && sshAttempt && sshTestIpc(sshRun, () => editor.cancelSshTest(sshAttempt)), [sshRun, sshAttempt, editor]);
  const sshTargets = useMemo(() => (props.targets ?? []).flatMap(({ profile }) => profile.defaultMethod === "ssh"
    && profile.ssh.transport.kind === "direct" && ["agent", "keyFile", "savedPassword"].includes(profile.ssh.auth.kind)
    && profile.id !== draft.id ? [profile] : []), [props.targets, draft.id]);
  const groups = useMemo(() => groupOptions(props.groups), [props.groups]);

  if (status.kind === "closed") return null;
  const locked = status.kind === "saving" || closingState;
  const title = editor.targetRevision === null ? "세션 추가" : "세션 편집";
  const close = () => void editor.close();
  const touch = editor.touch;
  // 저장된 SSM 대상은 새 노드를 고르기 전까지 그대로 둔다.
  const savedSsm = draft.defaultMethod === "ssm" ? draft.ssm
    : draft.defaultMethod === "ssh" && draft.ssh.transport.kind === "ssm" && draft.ssh.transport.instanceId ? draft.ssh.transport
      : desktop?.route.kind === "ssm" && desktop.route.instanceId ? desktop.route : null;
  // 닫는 중에는 SSM 조회를 멈추므로 선택 화면을 숨긴다.
  const ssmView = useSsm && !closingState && <>
    <SsmSelectionView state={ssm} regions={savedRegions} />
    {savedSsm && !selection && <div className="editor-field"><span>현재 노드</span> <output>{savedSsm.profile} / {savedSsm.region} / {savedSsm.instanceId}</output></div>}
    {["ssm.profile", "ssm.region", "ssm.instanceId"].map(field => error(field) && <div key={field} className="field-error">{error(field)}</div>)}
  </>;
  // 화면에 있는 필드의 오류는 필드 아래에만, 화면에 없는 경로는 상태 줄에 "입력 오류"로 표시한다.
  const failure = status.kind === "saveFailed" || status.kind === "testFailed" ? status : undefined;
  const failureText = state.deleted ? DELETED_TEXT : failure && (!failure.field ? failure.error
    : shownFields(draft).includes(failure.field) ? undefined : "입력 오류");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (editor.canSave()) void editor.save();
  };

  return (
    <dialog ref={dialog} className="connection-wizard session-editor" aria-label={title} onCancel={(event) => {
      event.preventDefault();
      close();
    }}>
      <form className="editor-form" onSubmit={submit}>
        <header className="editor-header">
          <h2>{title}</h2>
          <IconButton icon={X} label="닫기" small disabled={locked && status.kind !== "closeFailed"} onClick={close} />
        </header>
        {/* fieldset은 스크롤 컨테이너로 쓰면 Chromium에서 스크롤되지 않는다. 스크롤은 div가, 잠금은 fieldset이 맡는다. */}
        <div className="editor-body"><fieldset className="editor-lock" disabled={locked}>
          <Field label="이름" error={error("displayName")}>
            <input ref={nameInput} value={draft.displayName} onChange={event => editor.setName(event.target.value)} onBlur={() => touch("displayName")} />
          </Field>
          <Field label="그룹" error={error("groupId")}>
            <select value={draft.groupId ?? ""} onChange={event => editor.setGroup(event.currentTarget.value || undefined)}>
              <option value="">최상위</option>
              {groups.map(({ id, label }) => <option key={id} value={id}>{label}</option>)}
              {draft.groupId && !groups.some(({ id }) => id === draft.groupId) && <option value={draft.groupId}>{draft.groupId}</option>}
            </select>
          </Field>
          <div className="editor-field">
            <span>접속 방식</span>
            <MethodTiles value={draft.defaultMethod} disabled={locked} onSelect={editor.selectMethod} />
          </div>
          <div className="editor-method">
            {draft.defaultMethod === "local" && <LocalFields local={draft.local} edit={editor.editLocal} error={error} touch={touch} />}
            {draft.defaultMethod === "ssm" && ssmView}
            {draft.defaultMethod === "ssh" && <SshFields ssh={draft.ssh} edit={editor.editSsh} storedAuth={storedAuth} ssm={ssmView}
              savedPassword={savedPassword} pickKeyFile={props.pickKeyFile} error={error} touch={touch}
              password={props.password && {
                targetId: draft.id, saved: savedIdentity, actions: props.password,
                onSet: identity => { setPasswords.current.set(identityKey(identity), identity); },
              }} />}
            {draft.defaultMethod === "s3" && <S3Fields s3={draft.s3} edit={editor.editS3} error={error} touch={touch} />}
            {desktop && (draft.defaultMethod === "rdp" || draft.defaultMethod === "vnc") && <DesktopFields kind={draft.defaultMethod}
              desktop={desktop} edit={editor.editDesktop} sshTargets={sshTargets} ssm={ssmView} error={error} touch={touch} />}
          </div>
          {initial && (draft.defaultMethod === "local" || draft.defaultMethod === "ssh" || draft.defaultMethod === "ssm") && <ProfileShell targetId={initial.id} />}
          {initial && <ProfileAppearance targetId={initial.id} />}
        </fieldset></div>
        {sshRun && sshAttempt && sshIpc && <div className="ssh-test-terminal">
          <TerminalView key={sshRun.runId} active focusRequested label="SSH 시험 터미널" ipc={sshIpc} />
          <button type="button" onClick={() => void editor.cancelSshTest(sshAttempt)}>SSH 시험 닫기</button>
        </div>}
        <div className="editor-status">
          {status.kind === "testing" && <div role="status">시험 중</div>}
          {status.kind === "passed" && <div role="status">시험 성공</div>}
          {status.kind === "saving" && <div role="status">저장 중</div>}
          {status.kind === "closing" && !remoteCleanup && <div role="status">취소 중</div>}
          {remoteCleanup && <div role={remoteCleanup.kind === "cancelling" ? "status" : "alert"}>
            {remoteCleanup.kind === "cancelling" ? "시험 취소 중" : "종료 확인 불가"}: {remoteCleanup.target.profile} / {remoteCleanup.target.region} / {remoteCleanup.target.instanceId}
            {remoteCleanup.kind === "unconfirmed" && !locked && <button type="button" onClick={editor.retryCleanup}>종료 다시 확인</button>}
          </div>}
          {status.kind === "closeFailed" && !remoteCleanup && <div role="alert">{status.error}</div>}
          {failureText && <div role="alert">{failureText}</div>}
        </div>
        <footer className="editor-footer">
          {testSupported(draft) && <button type="button" disabled={!editor.canTest()} onClick={() => void editor.test()}>연결 시험</button>}
          <button type="submit" className="primary" disabled={!editor.canSave()}>저장</button>
          <button type="button" disabled={locked && status.kind !== "closeFailed"} onClick={close}>
            {status.kind === "closeFailed" && remoteCleanup ? "종료 다시 확인" : "취소"}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
