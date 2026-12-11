import { useEffect, useState, type ReactNode } from "react";
import { FolderOpen, KeyRound, RefreshCw, Search, Trash2, Vault, X } from "lucide-react";
import type { KeyKind, PasswordActions, PasswordIdentity, VaultItem, VaultProvider } from "../connectionIpc";
import { DeleteDialog } from "../DeleteDialog";
import type { SshAuth, SshInput } from "../profiles";
import { editError, identityKey, passwordIdentity, splitHostInput } from "../sessionEditorState";
import { section, updateSettings, useSettings } from "../../settings/settings";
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

/** Rust `vault_ipc.rs`의 잠금 해제 창 취소 문구다. */
const VAULT_CANCELLED = "잠금 해제 취소됨";

/** 저장된 비밀번호의 `저장됨`/`없음` 상태다. 열 때의 접속 신원만 조회하고, 바뀐 신원은 이 창에서 설정하기 전까지 `없음`이다. */
function PasswordStatus({ ssh, password, vault }: Readonly<{ ssh: SshInput; password: PasswordProps; vault: boolean }>) {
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
  const vaultItem = section(section(useSettings(), "profiles"), targetId).vaultItem;
  const [query, setQuery] = useState<string>();
  const [items, setItems] = useState<readonly VaultItem[]>();
  const [provider, setProvider] = useState<VaultProvider>("bitwarden");
  const [notice, setNotice] = useState<string>();
  const searching = query !== undefined;
  const { vaultSearch, vaultClose } = actions;
  const vaultImport = vault ? actions.vaultImport : undefined;
  // 검색 창이 열린 동안만 금고 세션이 있다. 창을 닫거나 편집 창이 사라지면 잠근다.
  useEffect(() => searching ? () => void vaultClose?.().catch(() => undefined) : undefined, [searching, vaultClose]);

  async function run(task: () => Promise<void>, pending: string) {
    setBusy(true);
    setError(undefined);
    setNotice(pending);
    try {
      await task();
      setNotice(undefined);
    } catch (reason) {
      const text = editError(reason).error;
      // 잠금 해제 창 취소는 오류가 아닌 상태로 보인다.
      setNotice(text === VAULT_CANCELLED ? text : undefined);
      if (text !== VAULT_CANCELLED) setError(text);
    } finally {
      setBusy(false);
    }
  }
  const search = () => vaultSearch && query?.trim() && void run(async () => setItems(await vaultSearch(query, provider)), "검색 중");
  /** 확인 창에서 저장하면 항목 ID를 설정에 남긴다. 다시 가져오기는 끝난 뒤 바로 잠근다. */
  const importItem = (itemId: string, close: boolean) => identity && vaultImport && void run(async () => {
    if (!await vaultImport(identity, itemId, close)) return;
    remember(true);
    onSet?.(identity);
    setQuery(undefined);
    setItems(undefined);
    await updateSettings({ profiles: { [targetId]: { vaultItem: itemId } } });
  }, "가져오는 중");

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
      {vaultImport && <IconButton icon={Vault} label="금고에서 가져오기" disabled={!identity || busy || searching}
        onClick={() => {
          // 1Password 항목 ID는 `<보관함 ID>/<항목 ID>`다. 검색 창을 열 때 기록된 항목의 금고를 고른다.
          setProvider(typeof vaultItem === "string" && vaultItem.includes("/") ? "1password" : "bitwarden");
          setQuery(ssh.host);
        }} />}
      {vaultImport && typeof vaultItem === "string" && <IconButton icon={RefreshCw} label="금고에서 다시 가져오기"
        disabled={!identity || busy || searching} onClick={() => importItem(vaultItem, true)} />}
    </span>
    {searching && <div className="vault-search">
      <span className="path-input">
        <select aria-label="금고" value={provider} disabled={busy}
          onChange={event => { setProvider(event.target.value as VaultProvider); setItems(undefined); setError(undefined); }}>
          <option value="bitwarden">Bitwarden</option>
          <option value="1password">1Password</option>
        </select>
        <input aria-label="금고 검색" value={query} spellCheck={false} onChange={event => setQuery(event.target.value)}
          onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); search(); } }} />
        <IconButton icon={Search} label="검색" disabled={busy || !query.trim()} onClick={search} />
        <IconButton icon={X} label="닫기" onClick={() => { setQuery(undefined); setItems(undefined); setNotice(undefined); }} />
      </span>
      {items?.map(item => <button key={item.id} type="button" disabled={busy} onClick={() => importItem(item.id, false)}>
        {item.username ? `${item.name} · ${item.username}` : item.name}
      </button>)}
    </div>}
    {(notice || (searching && items?.length === 0)) && <output role="status">{notice ?? "결과 없음"}</output>}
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
  const [pasteError, setPasteError] = useState<{ field: string; text: string }>();
  const keyPathError = pickError ?? error("ssh.auth.keyPath");
  // 취소(null)이면 입력값을 바꾸지 않는다. 실패는 입력 필드의 오류로 보인다.
  const pick = (kind: KeyKind, apply: (path: string) => void) => pickKeyFile && (() => {
    setPickError(undefined);
    pickKeyFile(kind).then(path => { if (path !== null) apply(path); }, reason => setPickError(editError(reason).error));
  });
  const text = (field: keyof SshInput & ("host" | "port" | "account" | "hostKeyFingerprint"), label: string, numeric?: true) =>
    <Field label={label} error={(field === pasteError?.field && pasteError.text) || error(`ssh.${field}`)}>
      <input value={ssh[field]} inputMode={numeric && "numeric"} spellCheck={false}
        onChange={event => { if (field === pasteError?.field) setPasteError(undefined); edit({ [field]: event.target.value }, `ssh.${field}`); }}
        onBlur={() => touch(`ssh.${field}`)}
        onPaste={field === "account" ? event => {
          // 계정 칸에도 비밀번호가 든 주소는 넣지 않는다.
          if (splitHostInput(event.clipboardData.getData("text")) !== "password") return;
          event.preventDefault();
          setPasteError({ field, text: "비밀번호가 든 주소" });
        } : field === "host" ? event => {
          const parts = splitHostInput(event.clipboardData.getData("text"));
          const input = event.currentTarget;
          // 비밀번호가 든 주소는 어느 칸에도 넣지 않는다. 나누기는 칸 전체를 바꾸는 붙여 넣기에서만 한다.
          if (parts === "password") {
            event.preventDefault();
            setPasteError({ field, text: "비밀번호가 든 주소" });
          } else if (parts && (input.value === "" || (input.selectionStart === 0 && input.selectionEnd === input.value.length))) {
            event.preventDefault();
            setPasteError(undefined);
            edit(parts, "ssh.host");
          }
        } : undefined} />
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
    {auth?.kind === "savedPassword" && password && <PasswordStatus ssh={ssh} password={password} vault={savedPassword} />}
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
