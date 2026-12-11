import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";

type Server = { name: string; state: "disabled" | "error" | "unapproved" | "running" | "stopped"; tools: number; error?: string; stderr?: string };
export type McpOverview = { servers: Server[]; error?: string; imported?: string[] };

const STATES: Record<Server["state"], string> = { disabled: "꺼짐", error: "오류", unapproved: "미승인", running: "실행 중", stopped: "중지" };

// env·헤더 값은 받지 않는다. 이름·상태·도구 수·오류·stderr 끝부분만 보인다.
export function McpPanel({ close }: { close(): void }) {
  const [state, setState] = useState<McpOverview | null>(null);
  const [error, setError] = useState("");
  const run = (job: Promise<McpOverview>) => {
    setError("");
    job.then(setState, reason => setError(String(reason)));
  };
  useEffect(() => run(invoke<McpOverview>("ai_mcp_status")), []);
  if (!state) return error ? <p role="alert">{error}</p> : null;
  return <>
    {error && <p role="alert">{error}</p>}
    {state.error && <p role="alert">{state.error}</p>}
    {state.imported && <p role="status">{state.imported.length ? `가져옴: ${state.imported.join(", ")}` : "가져온 서버 없음"}</p>}
    <h3>MCP 서버</h3>
    <ul aria-label="MCP 서버">
      {state.servers.map(server => <li key={server.name}>
        <strong>{server.name}</strong> {STATES[server.state]}{server.state === "running" && ` · 도구 ${server.tools}개`}
        {server.error && <span role="alert"> {server.error}</span>}
        {["running", "error", "unapproved"].includes(server.state) && <button type="button" onClick={() => run(invoke<McpOverview>("ai_mcp_restart", { name: server.name }))}>다시 시작</button>}
        {server.stderr && <details><summary>stderr</summary><pre>{server.stderr}</pre></details>}
      </li>)}
    </ul>
    <button type="button" onClick={() => {
      setError("");
      invoke("ai_mcp_open").then(close, reason => setError(String(reason)));
    }}>설정 파일 열기</button>
    <button type="button" onClick={() => run(invoke<McpOverview>("ai_mcp_import"))}>가져오기</button>
  </>;
}
