// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { AgentPanel, type Extensions } from "./AgentPanel";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let root: Root | undefined;
afterEach(() => { act(() => root?.unmount()); document.body.innerHTML = ""; invoke.mockReset(); });

async function mount(first: Extensions, close = vi.fn()) {
  invoke.mockResolvedValueOnce(first);
  const host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
  await act(async () => root!.render(<AgentPanel close={close} />));
  return host;
}

it("shows instructions status, import candidates and skills without file contents", async () => {
  const host = await mount({ instructions: null, candidates: ["codex"], skills: [
    { name: "deploy", description: "배포 절차" }, { name: "Bad", description: "", error: "폴더 이름이 스킬 이름 규칙에 맞지 않음" },
  ] });
  expect(invoke).toHaveBeenCalledWith("ai_extensions");
  expect(host.textContent).toContain("없음");
  expect(host.querySelector("ul")!.textContent).toBe("deploy 배포 절차Bad 폴더 이름이 스킬 이름 규칙에 맞지 않음");
  invoke.mockResolvedValueOnce({ instructions: ["AGENTS.md", 12, null], candidates: ["codex"], skills: [] });
  const button = [...host.querySelectorAll("button")].find(b => b.textContent === "~/.codex/AGENTS.md 가져오기")!;
  await act(async () => button.click());
  expect(invoke).toHaveBeenLastCalledWith("ai_instructions_import", { source: "codex" });
  expect(host.textContent).toContain("~/.zxt/AGENTS.md · 12 B");
  expect(host.textContent).not.toContain("가져오기 ~");
});

it("shows an unreadable instructions file without import candidates", async () => {
  const host = await mount({ instructions: ["AGENTS.md", 14, "읽을 수 없는 인코딩"], candidates: ["codex"], skills: [] });
  expect(host.textContent).toContain("~/.zxt/AGENTS.md · 14 B · 읽을 수 없는 인코딩");
  expect([...host.querySelectorAll("button")].map(b => b.textContent)).not.toContain("~/.codex/AGENTS.md 가져오기");
});

it("imports a skill folder and shows a failure", async () => {
  const host = await mount({ instructions: ["AGENTS.md", 3, null], candidates: [], skills: [] });
  invoke.mockRejectedValueOnce("같은 이름의 스킬 있음");
  const button = [...host.querySelectorAll("button")].find(b => b.textContent === "스킬 폴더 가져오기")!;
  await act(async () => button.click());
  expect(invoke).toHaveBeenLastCalledWith("ai_skill_import");
  expect(host.querySelector("[role=alert]")!.textContent).toBe("같은 이름의 스킬 있음");
});

it("opens the instructions file in an editor tab and the skills folder", async () => {
  const close = vi.fn();
  const host = await mount({ instructions: null, candidates: [], skills: [] }, close);
  const click = async (label: string) => {
    const button = [...host.querySelectorAll("button")].find(b => b.textContent === label)!;
    await act(async () => button.click());
  };
  invoke.mockResolvedValueOnce(undefined);
  await click("스킬 폴더 열기");
  expect(invoke).toHaveBeenLastCalledWith("ai_skills_open");
  expect(close).not.toHaveBeenCalled();
  invoke.mockRejectedValueOnce("편집기 탭을 열지 못함");
  await click("지침 파일 열기");
  expect(invoke).toHaveBeenLastCalledWith("ai_instructions_open");
  expect(host.querySelector("[role=alert]")!.textContent).toBe("편집기 탭을 열지 못함");
  invoke.mockResolvedValueOnce(undefined);
  await click("지침 파일 열기");
  expect(close).toHaveBeenCalledOnce();
});
