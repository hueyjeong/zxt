import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";

type Skill = { name: string; description: string; error?: string };
export type Extensions = { instructions: [string, number, string | null] | null; candidates: string[]; skills: Skill[] };

const SOURCES: Record<string, string> = { claude: "~/.claude/CLAUDE.md", codex: "~/.codex/AGENTS.md" };

// 파일 내용은 받지 않는다. 이름·크기·설명·오류만 보인다.
export function AgentPanel({ close }: { close(): void }) {
  const [state, setState] = useState<Extensions | null>(null);
  const [error, setError] = useState("");
  const run = (job: Promise<Extensions>) => {
    setError("");
    job.then(setState, reason => setError(String(reason)));
  };
  useEffect(() => run(invoke<Extensions>("ai_extensions")), []);
  if (!state) return error ? <p role="alert">{error}</p> : null;
  const [file, size, status] = state.instructions ?? [];
  return <>
    {error && <p role="alert">{error}</p>}
    <h3>지침</h3>
    <p>{file ? `~/.zxt/${file} · ${size} B${status ? ` · ${status}` : ""}` : "없음"}</p>
    <button type="button" onClick={() => {
      setError("");
      invoke("ai_instructions_open").then(close, reason => setError(String(reason)));
    }}>지침 파일 열기</button>
    {!file && state.candidates.map(source =>
      <button key={source} type="button" onClick={() => run(invoke<Extensions>("ai_instructions_import", { source }))}>
        {SOURCES[source] ?? source} 가져오기
      </button>)}
    <h3>스킬</h3>
    <ul aria-label="스킬">
      {state.skills.map(skill => <li key={skill.name}>
        <strong>{skill.name}</strong> {skill.error ? <span role="alert">{skill.error}</span> : skill.description}
      </li>)}
    </ul>
    <button type="button" onClick={() => run(invoke<Extensions>("ai_skill_import"))}>스킬 폴더 가져오기</button>
    <button type="button" onClick={() => invoke("ai_skills_open").catch(reason => setError(String(reason)))}>스킬 폴더 열기</button>
  </>;
}
