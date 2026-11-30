import { useEffect, useState, type ReactNode } from "react";
import { FolderOpen, KeyRound, Trash2 } from "lucide-react";
import type { KeyKind, PasswordActions, PasswordIdentity } from "../connectionIpc";
import { DeleteDialog } from "../DeleteDialog";
import type { SshAuth, SshInput } from "../profiles";
import { editError, identityKey, passwordIdentity } from "../sessionEditorState";
import { IconButton } from "../../ui/controls";
import { Field, type FieldProps } from "./Field";

/** 저장 비밀번호 상태와 설정·삭제다. `saved`는 열 때 저장되어 있던 세션의 접속 신원이다. */
export type PasswordProps = Readonly<{
  targetId: string;
  saved?: PasswordIdentity;
  actions: PasswordActions;
  /** 이 창에서 비밀번호를 설정한 접속 신원을 알린다. */
  onSet?(identity: PasswordIdentity): void;
}>;

type Props = FieldProps & Readonly<{
  ssh: SshInput;
  edit(change: Partial<SshInput>, field?: string): void;
  storedAuth: boolean;
  /** OS 자격 증명 저장소에 비밀번호를 저장할 수 있는지다. */
  savedPassword?: boolean;
  /** 연결 경로가 AWS SSM 경유일 때 경로 아래에 놓을 노드 선택이다. */
  ssm?: ReactNode;
  /** 키 파일 경로 입력 옆의 찾아보기다. 없으면 단추를 두지 않는다. */
  pickKeyFile?(kind: KeyKind): Promise<string | null>;
  password?: PasswordProps;
}>;

const authLabels = {
  agent: "SSH Agent",
  keyFile: "키 파일",
  manualPassword: "직접 입력",
  savedPassword: "저장된 비밀번호",
  storedPassword: "저장된 인증 사용",
} satisfies Record<SshAuth["kind"], string>;

/** 저장된 비밀번호의 `저장됨`/`없음` 상태다. 열 때의 접속 신원만 조회하고, 바뀐 신원은 이 창에서 설정하기 전까지 `없음`이다. */
function PasswordStatus({ ssh, password }: Readonly<{ ssh: SshInput; password: PasswordProps }>) {
  const { targetId, saved, actions, onSet } = password;
  const [known, setKnown] = useState<ReadonlyMap<string, boolean>>(new Map());
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const savedKey = saved && identityKey(saved);
  useEffect(() => {
    if (!saved) return;
    let active = true;
    actions.passwordState(saved).then(({ passwordSaved }) => {
      if (active) setKnown(map => new Map(map).set(identityKey(saved), passwordSaved));
    }, reason => { if (active) setError(editError(reason).error); });
    return () => { active = false; };
    // 렌더마다 새로 만든 같은 신원은 다시 조회하지 않는다.
  }, [savedKey, actions]);
  const identity = passwordIdentity(targetId, ssh);
  const key = identity && identityKey(identity);
  const stored = key !== null && known.get(key) === true;
  const remember = (value: boolean) => key && setKnown(map => new Map(map).set(key, value));

  async function set() {
    if (!identity) return;
    setBusy(true);
    setError(undefined);
    try {
      const { passwordSaved } = await actions.setPassword(identity);
      remember(passwordSaved);
      if (passwordSaved) onSet?.(identity);
    } catch (reason) {
      // 바꾸기는 옛 값을 먼저 지우므로 실패하면 없음으로 표시한다.
      remember(false);
      setError(editError(reason).error);
    } finally {
      setBusy(false);
    }
  }

  return <div className="editor-field">
    <span>비밀번호</span>
    <span className="password-status">
      <output>{stored ? "저장됨" : "없음"}</output>
      <IconButton icon={KeyRound} label="비밀번호 설정" disabled={!identity || busy} onClick={() => void set()} />
      <IconButton icon={Trash2} label="비밀번호 삭제" disabled={!stored || busy} onClick={() => setConfirming(true)} />
    </span>
    {error && <div className="field-error">{error}</div>}
    {confirming && identity && <DeleteDialog name={`${identity.account}@${identity.host}:${identity.port} 비밀번호`}
      onClose={() => setConfirming(false)}
      onDelete={async () => {
        await actions.deletePassword(identity);
        remember(false);
        setError(undefined);
      }} />}
  </div>;
}

type PathInputProps = Readonly<{
  label: string;
  value: string;
  onChange(value: string): void;
  onBlur(): void;
  onPick?(): void;
  "aria-invalid"?: boolean;
  "aria-describedby"?: string;
}>;

/** 경로 입력과 찾아보기 단추다. 단추 이름이 입력의 이름에 섞이지 않게 입력에 이름을 직접 준다. */
function PathInput({ label, value, onChange, onBlur, onPick, ...aria }: PathInputProps) {
  return <span className="path-input">
    <input {...aria} aria-label={label} value={value} spellCheck={false} onBlur={onBlur} onChange={event => onChange(event.target.value)} />
    {onPick && <IconButton icon={FolderOpen} label="찾아보기" onClick={onPick} />}
  </span>;
}

export function SshFields({ ssh, edit, storedAuth, savedPassword = false, ssm, pickKeyFile, password, error, touch }: Props) {
  const { auth } = ssh;
  const [pickError, setPickError] = useState<string>();
  const keyPathError = pickError ?? error("ssh.auth.keyPath");
  // 취소(null)이면 입력값을 바꾸지 않는다. 실패는 입력 필드의 오류로 보인다.
  const pick = (kind: KeyKind, apply: (path: string) => void) => pickKeyFile && (() => {
    setPickError(undefined);
    pickKeyFile(kind).then(path => { if (path !== null) apply(path); }, reason => setPickError(editError(reason).error));
  });
  const text = (field: keyof SshInput & ("host" | "port" | "account" | "hostKeyFingerprint"), label: string, numeric?: true) =>
    <Field label={label} error={error(`ssh.${field}`)}>
      <input value={ssh[field]} inputMode={numeric && "numeric"} spellCheck={false}
        onChange={event => edit({ [field]: event.target.value }, `ssh.${field}`)} onBlur={() => touch(`ssh.${field}`)} />
    </Field>;
  return <>
    {text("host", "호스트")}
    {text("port", "포트", true)}
    {text("account", "계정")}
    <Field label="연결 경로">
      <select value={ssh.transport.kind} onChange={event => {
        edit({ transport: event.currentTarget.value === "ssm" ? { kind: "ssm" } : { kind: "direct" } });
      }}>
        <option value="direct">직접 연결</option>
        <option value="ssm">AWS SSM 경유</option>
      </select>
    </Field>
    {ssh.transport.kind === "ssm" && ssm}
    <Field label="인증 방식" error={error("ssh.auth")}>
      <select value={auth?.kind ?? ""} onBlur={() => touch("ssh.auth")} onChange={event => {
        setPickError(undefined);
        switch (event.currentTarget.value) {
          case "agent": edit({ auth: { kind: "agent", publicKeyPath: "" } }, "ssh.auth"); break;
          case "keyFile": edit({ auth: { kind: "keyFile", privateKeyPath: "" } }, "ssh.auth"); break;
          case "manualPassword": edit({ auth: { kind: "manualPassword" } }, "ssh.auth"); break;
          case "savedPassword": edit({ auth: { kind: "savedPassword" } }, "ssh.auth"); break;
          case "storedPassword": edit({ auth: { kind: "storedPassword", itemId: "" } }, "ssh.auth"); break;
          default: edit({ auth: null }, "ssh.auth");
        }
      }}>
        <option value="">인증 방식 선택</option>
        {Object.entries(authLabels).map(([value, label]) => <option key={value} value={value}
          disabled={(value === "storedPassword" && !storedAuth) || (value === "savedPassword" && !savedPassword)}>{label}</option>)}
      </select>
    </Field>
    {auth?.kind === "savedPassword" && password && <PasswordStatus ssh={ssh} password={password} />}
    {auth?.kind === "agent" && <Field label="Agent 공개 키 파일 경로" error={keyPathError}>
      <PathInput label="Agent 공개 키 파일 경로" value={auth.publicKeyPath} onBlur={() => touch("ssh.auth.keyPath")}
        onChange={publicKeyPath => { setPickError(undefined); edit({ auth: { kind: "agent", publicKeyPath } }, "ssh.auth.keyPath"); }}
        onPick={pick("public", publicKeyPath => edit({ auth: { kind: "agent", publicKeyPath } }, "ssh.auth.keyPath"))} />
    </Field>}
    {auth?.kind === "keyFile" && <Field label="개인 키 파일 경로" error={keyPathError}>
      <PathInput label="개인 키 파일 경로" value={auth.privateKeyPath} onBlur={() => touch("ssh.auth.keyPath")}
        onChange={privateKeyPath => { setPickError(undefined); edit({ auth: { kind: "keyFile", privateKeyPath } }, "ssh.auth.keyPath"); }}
        onPick={pick("private", privateKeyPath => edit({ auth: { kind: "keyFile", privateKeyPath } }, "ssh.auth.keyPath"))} />
    </Field>}
    {auth?.kind === "storedPassword" && <Field label="저장 암호 항목 ID" error={error("ssh.auth.itemId")}>
      <input value={auth.itemId} spellCheck={false} onBlur={() => touch("ssh.auth.itemId")}
        onChange={event => edit({ auth: { kind: "storedPassword", itemId: event.target.value } }, "ssh.auth.itemId")} />
    </Field>}
    {text("hostKeyFingerprint", "호스트 키 SHA256 지문 (선택)")}
  </>;
}
