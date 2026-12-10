// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { McpPanel, type McpOverview } from "./McpPanel";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
afterEach(() => { act(() => root?.unmount()); document.body.innerHTML = ""; invoke.mockReset(); });

async function mount(first: McpOverview, close = vi.fn()) {
  invoke.mockResolvedValueOnce(first);
  const host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
  await act(async () => root!.render(<McpPanel close={close} />));
  return host;
}

const button = (host: HTMLElement, text: string) => [...host.querySelectorAll("button")].find(b => b.textContent === text)!;

it("lists servers with status, tool count, errors and stderr and restarts a running server", async () => {
  const host = await mount({ servers: [
    { name: "files", state: "running", tools: 3, stderr: "started" },
    { name: "web", state: "error", tools: 0, error: "환경 변수 없음: TOKEN" },
    { name: "off", state: "disabled", tools: 0 },
  ] });
  expect(invoke).toHaveBeenCalledWith("ai_mcp_status");
  const items = [...host.querySelectorAll("li")].map(li => li.textContent);
  expect(items).toEqual(["files 실행 중 · 도구 3개다시 시작stderrstarted", "web 오류 환경 변수 없음: TOKEN다시 시작", "off 꺼짐"]);
  invoke.mockResolvedValueOnce({ servers: [{ name: "files", state: "stopped", tools: 0 }] });
  await act(async () => button(host, "다시 시작").click());
  expect(invoke).toHaveBeenLastCalledWith("ai_mcp_restart", { name: "files" });
  expect(host.querySelector("li")!.textContent).toBe("files 중지");
});

it("opens the config file, imports and shows a config error", async () => {
  const close = vi.fn();
  const host = await mount({ servers: [], error: "mcp.json: mcpServers 없음" }, close);
  expect(host.querySelector("[role=alert]")!.textContent).toBe("mcp.json: mcpServers 없음");
  invoke.mockResolvedValueOnce(undefined);
  await act(async () => button(host, "설정 파일 열기").click());
  expect(invoke).toHaveBeenLastCalledWith("ai_mcp_open");
  expect(close).toHaveBeenCalled();
  invoke.mockResolvedValueOnce({ servers: [{ name: "a", state: "stopped", tools: 0 }], imported: ["a", "b"] });
  await act(async () => button(host, "가져오기").click());
  expect(host.querySelector("[role=status]")!.textContent).toBe("가져옴: a, b");
  invoke.mockResolvedValueOnce({ servers: [], imported: [] });
  await act(async () => button(host, "가져오기").click());
  expect(host.querySelector("[role=status]")!.textContent).toBe("가져온 서버 없음");
  invoke.mockRejectedValueOnce("JSON 형식 오류");
  await act(async () => button(host, "가져오기").click());
  expect(invoke).toHaveBeenLastCalledWith("ai_mcp_import");
  expect(host.textContent).toContain("JSON 형식 오류");
});
