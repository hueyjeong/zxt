import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { PERMISSION_MODES, type PermissionMode } from "../ai/contracts";
import type { SavedConnections } from "../connections/connectionIpc";
import { section, useSettings, type RawSettings } from "./settings";

// 규칙 형식은 `ai/agent/permission.rs`의 `Rule::parse`를 따른다. `target`이 없으면 `*`다.
type Rule = { pattern?: unknown; target?: unknown };
const KINDS = [["allow", "허용"], ["ask", "확인"], ["deny", "거부"]] as const;

export function PermissionsPanel({ save }: { save(patch: RawSettings): void }) {
  const permissions = section(useSettings(), "permissions");
  const mode: PermissionMode = permissions.mode === "readAuto" || permissions.mode === "fullAuto" ? permissions.mode : "ask";
  const [names, setNames] = useState<ReadonlyMap<string, string>>(new Map());
  useEffect(() => {
    invoke<SavedConnections>("connections_load", {})
      .then(saved => setNames(new Map(saved.targets.map(({ profile }) => [profile.id, profile.displayName]))), () => {});
  }, []);
  const target = (rule: Rule) => {
    const id = typeof rule.target === "string" ? rule.target : "*";
    return id === "*" ? "모든 대상" : names.get(id) ?? id;
  };

  return <>
    <h3>실행 모드</h3>
    <div className="settings-row">
      <label>모드<select className="ui-field" value={mode} onChange={e => save({ permissions: { mode: e.target.value } })}>
        {Object.entries(PERMISSION_MODES).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
      </select></label>
    </div>
    {KINDS.map(([kind, label]) => {
      const rules: Rule[] = Array.isArray(permissions[kind]) ? permissions[kind] : [];
      return <section key={kind} aria-label={label}>
        <h3>{label}</h3>
        <ul className="settings-rules">
          {rules.map((rule, index) => <li key={index}>
            <code>{String(rule.pattern)}</code>
            <span>{target(rule)}</span>
            <button type="button" aria-label={`${label} 규칙 ${String(rule.pattern)} 삭제`}
              onClick={() => save({ permissions: { [kind]: rules.filter((_, i) => i !== index) } })}>삭제</button>
          </li>)}
        </ul>
      </section>;
    })}
  </>;
}
