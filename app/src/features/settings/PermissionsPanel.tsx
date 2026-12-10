import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { PERMISSION_MODES, type PermissionMode } from "../ai/contracts";
import { DeleteDialog } from "../connections/DeleteDialog";
import type { SavedConnections } from "../connections/connectionIpc";
import { section, updateSettings, useSettings, type RawSettings } from "./settings";

const KINDS = [["allow", "허용"], ["ask", "확인"], ["deny", "거부"]] as const;
type Kind = (typeof KINDS)[number][0];
/** 내장 로컬 대상이다. `ai/agent/tools.rs`의 `LOCAL`과 그 이름이다. */
const BUILTIN: readonly [string, string][] = [["local", "내 PC"]];

const objectOf = (rule: unknown) => typeof rule === "object" && rule !== null && !Array.isArray(rule) ? rule as Record<string, unknown> : undefined;

/**
 * `ai/agent/permission.rs`의 `Rule::parse`와 같은 판정이다. `run:` 뒤에 단어가 하나 이상 있어야 한다.
 * `mcp:` 뒤는 비어 있지 않아야 하고, `*`는 끝에 하나만 오며 그 앞에 `__`가 있어야 한다.
 */
export function validRule(rule: unknown) {
  const pattern = objectOf(rule)?.pattern;
  if (typeof pattern === "string" && pattern.startsWith("mcp:")) {
    const tool = pattern.slice(4);
    const star = tool.indexOf("*");
    return tool !== "" && (star < 0 || (star === tool.length - 1 && tool.slice(0, star).includes("__")));
  }
  if (typeof pattern !== "string" || !pattern.startsWith("run:")) return false;
  const body = pattern.slice(4);
  return (body.endsWith(" *") ? body.slice(0, -2) : body).trim() !== "";
}

export function PermissionsPanel({ save }: { save(patch: RawSettings): void }) {
  const permissions = section(useSettings(), "permissions");
  const mode: PermissionMode = permissions.mode === "readAuto" || permissions.mode === "fullAuto" ? permissions.mode : "ask";
  const [names, setNames] = useState<ReadonlyMap<string, string>>(new Map(BUILTIN));
  const [namesError, setNamesError] = useState("");
  const [deleting, setDeleting] = useState<{ kind: Kind; index: number; name: string }>();
  useEffect(() => {
    invoke<SavedConnections>("connections_load", {})
      .then(saved => setNames(new Map([...BUILTIN, ...saved.targets.map(({ profile }): [string, string] => [profile.id, profile.displayName])])), error => setNamesError(String(error)));
  }, []);
  // `target`이 문자열이 아니면 Rust 로더처럼 모든 대상이다.
  const target = (rule: unknown) => {
    const pattern = objectOf(rule)?.pattern;
    if (typeof pattern === "string" && pattern.startsWith("mcp:")) return "MCP";
    const id = objectOf(rule)?.target;
    return typeof id !== "string" || id === "*" ? "모든 대상" : names.get(id) ?? id;
  };
  const pattern = (rule: unknown) => {
    const value = objectOf(rule)?.pattern;
    return typeof value === "string" ? value : JSON.stringify(rule) ?? String(rule);
  };
  const rulesOf = (kind: Kind): unknown[] => Array.isArray(permissions[kind]) ? permissions[kind] : [];

  return <>
    <h3>실행 모드</h3>
    <div className="settings-row">
      <label>모드<select className="ui-field" value={mode} onChange={e => save({ permissions: { mode: e.target.value } })}>
        {Object.entries(PERMISSION_MODES).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
      </select></label>
    </div>
    {namesError && <p role="alert">접속 이름 읽기 실패: {namesError}</p>}
    {KINDS.map(([kind, label]) => <section key={kind} aria-label={label}>
      <h3>{label}</h3>
      <ul className="settings-rules">
        {rulesOf(kind).map((rule, index) => {
          const name = `${pattern(rule)} · ${target(rule)}`;
          return <li key={index}>
            <code>{pattern(rule)}</code>
            <span>{validRule(rule) ? target(rule) : <span className="settings-invalid">형식 오류</span>}</span>
            <button type="button" aria-label={`${label} 규칙 ${pattern(rule)} 삭제`} onClick={() => setDeleting({ kind, index, name })}>삭제</button>
          </li>;
        })}
      </ul>
    </section>)}
    {deleting && <DeleteDialog name={deleting.name} onClose={() => setDeleting(undefined)}
      onDelete={() => updateSettings({ permissions: { [deleting.kind]: rulesOf(deleting.kind).filter((_, i) => i !== deleting.index) } }).then(() => {})} />}
  </>;
}
