// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createLocalConnectionIpc } from "./connectionIpc";
import type { SavedConnections } from "./connectionIpc";
import type { ConnectionTestDraft, SavedTarget } from "./profiles";
import { SessionEditor, type SessionEditorProps } from "./SessionEditor";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => false }));
vi.mock("../terminal/TerminalView", () => ({ TerminalView: () => null }));
vi.mock("../ssm/ssmDiscovery", () => ({
  createSsmDiscovery: () => ({
    listProfiles: async () => ({ ok: true, value: [{ name: "company-sso", kind: "sso" }] }),
    firstLogin: async () => ({ ok: true, value: undefined }),
    openInstallGuide: async () => ({ ok: true, value: undefined }),
    configuredRegion: async () => ({ ok: true, value: "ap-northeast-2" }),
    listOnlineNodes: async () => ({ ok: true, value: { caller: null, nodes: [
      { instanceId: "i-0123456789abcdef0", name: "web" }, { instanceId: "i-0fedcba9876543210", name: "api" },
    ] } }),
    relogin: async () => ({ ok: true, value: undefined }),
  }),
}));

const node = { profile: "company-sso", region: "ap-northeast-2", instanceId: "i-0123456789abcdef0" };
const sshTarget = (id: string, displayName: string, auth: { kind: "agent"; publicKeyPath: string } | { kind: "manualPassword" },
  transport: { kind: "direct" } | ({ kind: "ssm" } & typeof node) = { kind: "direct" }) => ({
  revision: 1, profile: { id, groupId: "work", displayName, defaultMethod: "ssh" as const, ssh: {
    host: "dev.example.test", port: 22, account: "deploy", transport, auth,
  } } satisfies SavedTarget,
});
const groups: SavedConnections["groups"] = [
  { revision: 1, profile: { id: "work", displayName: "회사" } },
  { revision: 1, profile: { id: "dev", displayName: "개발", parentId: "work" } },
  { revision: 1, profile: { id: "db", displayName: "DB", parentId: "dev" } },
  { revision: 1, profile: { id: "home", displayName: "집" } },
];

let host: HTMLDivElement;
let root: Root;
const actions = {
  test: vi.fn(async (attempt: ConnectionTestDraft) => ({ draftId: attempt.draftId, draftVersion: attempt.draftVersion, runId: "run" })),
  cancelTest: vi.fn(async () => { }),
  save: vi.fn(async () => { }),
  saveTarget: vi.fn(async () => ({ revision: 1 })),
  onClose: vi.fn(),
};

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) { this.setAttribute("open", ""); },
    close(this: HTMLDialogElement) { this.removeAttribute("open"); },
  });
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

async function render(props: Partial<SessionEditorProps> = {}) {
  await act(async () => root.render(<SessionEditor request={{}} groups={groups} {...actions} {...props} />));
}
const button = (name: string) => [...host.querySelectorAll("button")].find(item => (item.getAttribute("aria-label") ?? item.textContent) === name);
const press = (name: string) => act(async () => { button(name)!.click(); });
const labels = () => [...host.querySelectorAll(".editor-method label, .editor-method .editor-field > span")]
  .map(item => (item.firstChild?.textContent || item.textContent)?.trim());
const control = (name: string) => [...host.querySelectorAll("label")].find(item => item.firstChild?.textContent?.trim() === name)
  ?.querySelector<HTMLInputElement | HTMLSelectElement>("input, select") ?? undefined;
const errorOf = (name: string) => control(name)?.closest(".editor-field")?.querySelector(".field-error")?.textContent;
const options = (name: string) => [...(control(name) as HTMLSelectElement).options].map(option => option.textContent);
async function type(name: string, value: string) {
  const input = control(name)!;
  await act(async () => {
    const prototype = input instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event(input instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
  });
}
async function blur(name: string) {
  await act(async () => { control(name)!.dispatchEvent(new FocusEvent("focusout", { bubbles: true })); });
}
const method = (label: string) => act(async () => {
  [...host.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(item => item.textContent === label)!.click();
});
const nodeRadio = (instanceId: string) => host.querySelector<HTMLInputElement>(`[role="radiogroup"] input[value="${instanceId}"]`);
const checkedNode = () => host.querySelector<HTMLInputElement>('[role="radiogroup"] input:checked')?.value;
async function chooseNode(instanceId = node.instanceId) {
  await type("프로필", node.profile);
  await vi.waitFor(() => expect(nodeRadio(instanceId)).not.toBeNull());
  await act(async () => { nodeRadio(instanceId)!.click(); });
}
const saved = () => (actions.saveTarget.mock.calls as unknown[][])[0][0] as { targetRevision: number | null; target: SavedTarget };

describe("세션 추가", () => {
  it("여섯 방식 모두 한 화면에서 입력해 저장한다", async () => {
    const fill: Record<string, () => Promise<void>> = {
      로컬: () => type("시작 디렉터리", "C:\\work"),
      SSH: async () => {
        await type("호스트", "ssh.example.test");
        await type("계정", "deploy");
        await type("인증 방식", "keyFile");
        await type("개인 키 파일 경로", "C:\\keys\\id");
      },
      "AWS SSM": chooseNode,
      S3: async () => {
        await type("IAM Identity Center 프로필", "company");
        await type("버킷 리전", "ap-northeast-2");
        await type("버킷", "company-dev");
      },
      RDP: () => type("호스트", "win.example.test"),
      VNC: () => type("호스트", "vnc.example.test"),
    };
    const expected = ["local", "ssh", "ssm", "s3", "rdp", "vnc"];
    for (const [index, label] of Object.keys(fill).entries()) {
      await render({ request: { groupId: "dev" } });
      expect(host.querySelector("h2")?.textContent).toBe("세션 추가");
      await type("이름", `세션 ${label}`);
      await method(label);
      expect(button("저장")!.disabled).toBe(label !== "로컬");
      await fill[label]();
      expect(button("저장")!.disabled, label).toBe(false);
      await press("저장");
      expect(saved()).toMatchObject({ targetRevision: null, target: { groupId: "dev", displayName: `세션 ${label}`, defaultMethod: expected[index] } });
      expect(actions.onClose).toHaveBeenCalledWith(expect.objectContaining({ kind: "saved" }));
      await act(async () => root.unmount());
      root = createRoot(host);
      vi.clearAllMocks();
    }
  });

  it("방식을 바꾸면 그 방식의 필드만 표시하고 방향키로 방식을 고른다", async () => {
    await render();
    const radios = () => [...host.querySelectorAll<HTMLButtonElement>('[role="radiogroup"][aria-label="접속 방식"] [role="radio"]')];
    expect(radios().map(item => item.textContent)).toEqual(["로컬", "SSH", "AWS SSM", "S3", "RDP", "VNC"]);
    expect(labels()).toEqual(["셸", "시작 디렉터리"]);
    await method("SSH");
    expect(labels()).toEqual(["호스트", "포트", "계정", "연결 경로", "인증 방식", "호스트 키 SHA256 지문 (선택)"]);
    await type("연결 경로", "ssm");
    expect(host.querySelector(".editor-method legend")?.textContent).toBe("AWS Systems Manager");
    await method("S3");
    expect(labels()).toEqual(["IAM Identity Center 프로필", "버킷 리전", "버킷", "접두어 (선택)"]);
    await method("RDP");
    expect(labels()).toEqual(["연결 경로", "호스트", "포트", "TLS 전용 허용"]);
    await act(async () => { radios()[4].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true })); });
    expect(radios()[5].getAttribute("aria-checked")).toBe("true");
    expect(document.activeElement).toBe(radios()[5]);
    expect(labels()).toEqual(["연결 경로", "호스트", "포트"]);
  });

  it("RDP 연결 경로 문구와 SSH 세션 후보를 표시한다", async () => {
    await render({ targets: [
      sshTarget("key-ssh", "키 SSH", { kind: "agent", publicKeyPath: "C:\\keys\\id.pub" }),
      sshTarget("pw-ssh", "암호 SSH", { kind: "manualPassword" }),
      sshTarget("ssm-ssh", "SSM SSH", { kind: "agent", publicKeyPath: "C:\\keys\\id.pub" }, { kind: "ssm", ...node }),
    ] });
    await method("RDP");
    expect(options("연결 경로")).toEqual(["직접 연결", "SSH 터널 경유", "AWS SSM 경유"]);
    expect(button("연결 시험")).toBeUndefined();
    await type("연결 경로", "ssh");
    expect(options("SSH 세션")).toEqual(["SSH 세션 선택", "키 SSH"]);
    expect(control("SSH 세션")!.value).toBe("key-ssh");
    await type("이름", "윈도");
    await type("호스트", "10.0.1.25");
    await press("저장");
    expect(saved().target).toMatchObject({ rdp: { host: "10.0.1.25", port: 3389, tlsOnly: false, route: { kind: "ssh", targetId: "key-ssh" } } });
  });

  it("RDP 직접 연결을 IP 주소로 저장하고 VNC 직접 연결은 호스트와 포트로 표시한다", async () => {
    await render();
    await type("이름", "윈도");
    await method("RDP");
    await type("호스트", "10.0.1.25");
    await press("저장");
    expect(saved().target).toEqual({ id: expect.any(String), displayName: "윈도", defaultMethod: "rdp",
      rdp: { host: "10.0.1.25", port: 3389, tlsOnly: false, route: { kind: "direct" } } });
    await act(async () => root.unmount());
    root = createRoot(host);
    await render();
    await method("VNC");
    expect(labels()).toEqual(["연결 경로", "호스트", "포트"]);
    expect(control("포트")!.value).toBe("5900");
    expect(button("연결 시험")).toBeUndefined();
  });

  it("그룹 선택에 중첩 그룹을 들여 써서 표시하고 최상위를 맨 위에 둔다", async () => {
    await render({ request: { groupId: "db" } });
    expect(options("그룹")).toEqual(["최상위", "회사", "\u00a0\u00a0\u00a0개발", "\u00a0".repeat(6) + "DB", "집"]);
    expect(control("그룹")!.value).toBe("db");
    await type("그룹", "");
    await type("이름", "셸");
    await press("저장");
    expect(saved().target).not.toHaveProperty("groupId");
  });

  it("빈 필수 입력은 건드린 뒤에, 형식 오류는 바로 필드 아래에 표시한다", async () => {
    await render();
    expect(host.querySelectorAll('[role="alert"]')).toHaveLength(0);
    await blur("이름");
    expect(errorOf("이름")).toBe("필수 입력");
    await method("RDP");
    expect(errorOf("호스트")).toBeUndefined();
    await type("호스트", "127.1");
    expect(errorOf("호스트")).toBe("호스트 형식 오류");
    await type("포트", "0");
    expect(errorOf("포트")).toBe("포트 형식 오류");
    expect(button("저장")!.disabled).toBe(true);
  });

  it("Rust 검증 오류를 해당 필드 아래에, 충돌을 상태 줄에 표시하고 입력을 유지한다", async () => {
    actions.saveTarget.mockRejectedValueOnce({ kind: "invalid", field: "desktop.host" }).mockRejectedValueOnce({ kind: "conflict" });
    await render();
    await type("이름", "윈도");
    await method("RDP");
    await type("호스트", "win.example.test");
    await press("저장");
    expect(errorOf("호스트")).toBe("호스트 형식 오류");
    await press("저장");
    expect(errorOf("호스트")).toBeUndefined();
    expect(host.querySelector(".editor-status [role=\"alert\"]")?.textContent).toBe("다른 작업이 세션을 변경했습니다");
    expect(control("호스트")!.value).toBe("win.example.test");
    expect(actions.onClose).not.toHaveBeenCalled();
  });
});

describe("키 파일 찾아보기", () => {
  const pickKeyFile = createLocalConnectionIpc().pickKeyFile;
  const keyTarget = (auth: { kind: "agent"; publicKeyPath: string }) => sshTarget("server", "서버", auth).profile;

  it("Agent 공개 키 경로를 고른 파일로 채운다", async () => {
    vi.mocked(invoke).mockResolvedValueOnce("C:\\keys\\new.pub");
    await render({ request: { target: keyTarget({ kind: "agent", publicKeyPath: "C:\\keys\\id.pub" }), revision: 1 }, pickKeyFile });
    await press("찾아보기");
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("connection_pick_key_file", { kind: "public" });
    expect(control("Agent 공개 키 파일 경로")!.value).toBe("C:\\keys\\new.pub");
  });

  it("개인 키 경로는 개인 키 종류로 고른다", async () => {
    vi.mocked(invoke).mockResolvedValueOnce("C:\\keys\\id_ed25519");
    await render({ pickKeyFile });
    await method("SSH");
    await type("인증 방식", "keyFile");
    await press("찾아보기");
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("connection_pick_key_file", { kind: "private" });
    expect(control("개인 키 파일 경로")!.value).toBe("C:\\keys\\id_ed25519");
  });

  it("취소하면 입력값을 그대로 둔다", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(null);
    await render({ request: { target: keyTarget({ kind: "agent", publicKeyPath: "C:\\keys\\id.pub" }), revision: 1 }, pickKeyFile });
    await press("찾아보기");
    expect(control("Agent 공개 키 파일 경로")!.value).toBe("C:\\keys\\id.pub");
    expect(errorOf("Agent 공개 키 파일 경로")).toBeUndefined();
  });

  it("오류가 나면 필드 오류로 보이고 입력하면 사라진다", async () => {
    vi.mocked(invoke).mockRejectedValueOnce({ kind: "invalid", field: "ssh.auth.keyPath" });
    await render({ request: { target: keyTarget({ kind: "agent", publicKeyPath: "C:\\keys\\id.pub" }), revision: 1 }, pickKeyFile });
    await press("찾아보기");
    expect(errorOf("Agent 공개 키 파일 경로")).toBe("경로 형식 오류");
    expect(control("Agent 공개 키 파일 경로")!.value).toBe("C:\\keys\\id.pub");
    await type("Agent 공개 키 파일 경로", "C:\\keys\\other.pub");
    expect(errorOf("Agent 공개 키 파일 경로")).toBeUndefined();
  });
});

describe("세션 편집", () => {
  it("저장된 세션을 채워 열고 개정과 함께 저장한다", async () => {
    const target = sshTarget("server", "서버", { kind: "agent", publicKeyPath: "C:\\keys\\id.pub" });
    await render({ request: { target: target.profile, revision: 7 } });
    expect(host.querySelector("h2")?.textContent).toBe("세션 편집");
    expect(control("이름")!.value).toBe("서버");
    expect(control("그룹")!.value).toBe("work");
    expect(control("포트")!.value).toBe("22");
    expect(control("Agent 공개 키 파일 경로")!.value).toBe("C:\\keys\\id.pub");
    await type("포트", "2222");
    await press("저장");
    expect(actions.saveTarget).toHaveBeenCalledWith({ version: 2, targetRevision: 7, target: { ...target.profile, ssh: { ...target.profile.ssh, port: 2222 } } });
  });

  it("본문 스크롤은 fieldset이 아닌 요소가 맡고 그 안의 fieldset이 입력과 모양 영역을 잠근다", async () => {
    const target = sshTarget("server", "서버", { kind: "agent", publicKeyPath: "C:\\keys\\id.pub" });
    await render({ request: { target: target.profile, revision: 7 } });
    const body = host.querySelector(".editor-form > .editor-body")!;
    expect(body.tagName).toBe("DIV");
    const lock = body.querySelector(":scope > fieldset.editor-lock")!;
    expect(lock).not.toBeNull();
    expect(lock.contains(control("이름")!)).toBe(true);
    expect(lock.contains(host.querySelector(".profile-appearance"))).toBe(true);
  });

  it("셸 항목은 로컬·SSH·SSM 연결에서만 그린다", async () => {
    await render({ request: { target: { id: "node", displayName: "노드", defaultMethod: "ssm", ssm: node }, revision: 1 } });
    expect(control("셸")).toBeTruthy();
    await act(async () => { root.unmount(); });
    root = createRoot(host);
    await render({ request: { target: s3Target, revision: 1 } });
    expect(control("셸")).toBeFalsy();
  });

  it("시험에 성공하면 티켓으로 저장하고 시험 중 표시와 성공을 상태 줄에 둔다", async () => {
    const target = { id: "bucket", displayName: "버킷", defaultMethod: "s3",
      s3: { profile: "company", region: "ap-northeast-2", bucket: "dev", prefix: "" } } satisfies SavedTarget;
    await render({ request: { target, revision: 2 } });
    await press("연결 시험");
    expect(host.querySelector('.editor-status [role="status"]')?.textContent).toBe("시험 성공");
    await press("저장");
    expect(actions.save).toHaveBeenCalledWith({ run: { draftId: expect.any(String), draftVersion: 0, runId: "run" },
      draft: { version: 2, targetRevision: 2, target } });
    expect(actions.saveTarget).not.toHaveBeenCalled();
  });

  it("저장된 SSM 노드를 표시하고 닫기 아이콘은 취소와 같다", async () => {
    await render({ request: { target: { id: "node", displayName: "노드", defaultMethod: "ssm", ssm: node }, revision: 1 } });
    expect(host.textContent).toContain(`${node.profile} / ${node.region} / ${node.instanceId}`);
    expect(button("저장")!.disabled).toBe(false);
    await press("닫기");
    await vi.waitFor(() => expect(actions.onClose).toHaveBeenCalledWith({ kind: "cancelled", draftId: expect.any(String) }));
  });
});

const secondNode = "i-0fedcba9876543210";
const form = () => host.querySelector("form")!;
const statusAlert = () => host.querySelector('.editor-status [role="alert"]')?.textContent;
const s3Target = { id: "bucket", displayName: "버킷", defaultMethod: "s3",
  s3: { profile: "company", region: "ap-northeast-2", bucket: "dev", prefix: "" } } satisfies SavedTarget;

describe("편집 창 입력과 저장", () => {
  it("열리면 이름 입력에 포커스를 두고 제출은 저장할 수 있을 때만 저장한다", async () => {
    await render();
    expect(document.activeElement).toBe(control("이름"));
    expect([...form().querySelectorAll("button")].filter(item => item.type !== "button").map(item => item.textContent)).toEqual(["저장"]);
    await act(async () => { form().requestSubmit(); });
    expect(actions.saveTarget).not.toHaveBeenCalled();
    await type("이름", "셸");
    await method("SSH");
    await method("로컬");
    expect(actions.saveTarget).not.toHaveBeenCalled();
    await act(async () => { form().requestSubmit(); });
    expect(saved().target).toMatchObject({ displayName: "셸", defaultMethod: "local" });
  });

  it("필드 오류를 입력의 aria-describedby로 잇고 alert 역할을 쓰지 않는다", async () => {
    await render();
    await blur("이름");
    const input = control("이름")!;
    const fieldError = host.querySelector(".field-error")!;
    expect(fieldError.textContent).toBe("필수 입력");
    expect(fieldError.getAttribute("role")).toBeNull();
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(input.getAttribute("aria-describedby")).toBe(fieldError.id);
    expect(control("그룹")!.hasAttribute("aria-invalid")).toBe(false);
  });

  it("화면에 없는 Rust 검증 경로는 상태 줄에 입력 오류만 표시한다", async () => {
    actions.saveTarget.mockRejectedValueOnce({ kind: "invalid", field: "local.shell" });
    await render();
    await type("이름", "셸");
    await press("저장");
    expect(statusAlert()).toBe("입력 오류");
    expect(host.textContent).not.toContain("local.shell");
  });

  it("시험 시작의 invalid 오류는 필드 아래에, 문자열 오류는 상태 줄에 표시한다", async () => {
    actions.test.mockRejectedValueOnce({ kind: "invalid", field: "s3.bucket" }).mockRejectedValueOnce("버킷 없음");
    await render({ request: { target: s3Target, revision: 2 } });
    await press("연결 시험");
    expect(errorOf("버킷")).toBe("입력 오류");
    expect(statusAlert()).toBeUndefined();
    await press("연결 시험");
    expect(errorOf("버킷")).toBeUndefined();
    expect(statusAlert()).toBe("버킷 없음");
  });

  it("티켓 저장의 편집 오류를 필드 아래와 상태 줄에 표시한다", async () => {
    actions.save.mockRejectedValueOnce({ kind: "invalid", field: "s3.region" })
      .mockRejectedValueOnce({ kind: "conflict" }).mockRejectedValueOnce({ kind: "failed", message: "설정 파일 교체 실패" });
    await render({ request: { target: s3Target, revision: 2 } });
    await press("연결 시험");
    await press("저장");
    expect(errorOf("버킷 리전")).toBe("입력 오류");
    expect(statusAlert()).toBeUndefined();
    await press("저장");
    expect(statusAlert()).toBe("다른 작업이 세션을 변경했습니다");
    await press("저장");
    expect(statusAlert()).toBe("설정 파일 교체 실패");
    expect(actions.save).toHaveBeenCalledTimes(3);
    expect(actions.onClose).not.toHaveBeenCalled();
  });

  it("저장 암호 SSH는 연결 시험을 표시하지 않는다", async () => {
    await render({ capabilities: async () => ({ storedAuth: true }) });
    await method("SSH");
    expect(button("연결 시험")).toBeDefined();
    await type("인증 방식", "storedPassword");
    expect(button("연결 시험")).toBeUndefined();
  });

  it("그룹 선택에서 이름이 겹치는 그룹만 ID 앞 8자를 함께 표시한다", async () => {
    await render({ groups: [
      { revision: 1, profile: { id: "aaaaaaaa-1111", displayName: "데모" } },
      { revision: 1, profile: { id: "bbbbbbbb-2222", displayName: "데모" } },
      { revision: 1, profile: { id: "cccccccc-3333", displayName: "데모" } },
      { revision: 1, profile: { id: "home", displayName: "집" } },
    ] });
    expect(options("그룹")).toEqual(["최상위", "데모 aaaaaaaa", "데모 bbbbbbbb", "데모 cccccccc", "집"]);
  });

  it("저장 중 Esc를 무시한다", async () => {
    const pending = Promise.withResolvers<{ revision: number }>();
    actions.saveTarget.mockReturnValueOnce(pending.promise);
    await render();
    await type("이름", "셸");
    await press("저장");
    const cancel = new Event("cancel", { cancelable: true });
    await act(async () => { host.querySelector("dialog")!.dispatchEvent(cancel); });
    expect(cancel.defaultPrevented).toBe(true);
    expect(host.querySelector('.editor-status [role="status"]')?.textContent).toBe("저장 중");
    expect(actions.onClose).not.toHaveBeenCalled();
    await act(async () => pending.resolve({ revision: 1 }));
    expect(actions.onClose).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ kind: "saved" }));
  });
});

describe("SSM 노드 선택", () => {
  it("방식을 오간 뒤 화면의 노드 선택과 저장 초안의 노드가 같다", async () => {
    await render();
    await type("이름", "윈도");
    await method("RDP");
    await type("호스트", "win.example.test");
    await type("연결 경로", "ssm");
    await chooseNode(node.instanceId);
    await method("SSH");
    await type("연결 경로", "ssm");
    await chooseNode(secondNode);
    await method("RDP");
    expect(checkedNode()).toBe(secondNode);
    await press("저장");
    expect(saved().target).toMatchObject({ rdp: { route: { kind: "ssm", ...node, instanceId: secondNode } } });
  });

  it("이름 칸이 비어 있으면 고른 노드의 이름으로 채우고 저장 연결의 리전을 후보로 둔다", async () => {
    await render({ targets: [sshTarget("old", "기존", { kind: "manualPassword" }, { kind: "ssm", ...node, region: "eu-west-3" })] });
    await method("AWS SSM");
    await chooseNode(node.instanceId);
    expect((control("이름") as HTMLInputElement).value).toBe("web");
    expect(host.querySelector('datalist option[value="eu-west-3"]')).not.toBeNull();
  });

  it("RDP의 SSM 경로에서 AWS SSM 방식으로 바꾸면 현재 선택을 초안에 넣는다", async () => {
    await render();
    await type("이름", "노드");
    await method("RDP");
    await type("연결 경로", "ssm");
    await chooseNode(secondNode);
    await method("AWS SSM");
    expect(checkedNode()).toBe(secondNode);
    expect(host.querySelector(".field-error")).toBeNull();
    await press("저장");
    expect(saved().target).toMatchObject({ defaultMethod: "ssm", ssm: { ...node, instanceId: secondNode } });
  });
});

describe("편집 창 언마운트", () => {
  const native = () => ({ ...createLocalConnectionIpc(), onClose: vi.fn() });
  const cancelled = () => vi.mocked(invoke).mock.calls.filter(([command]) => command === "connection_test_cancel");
  let waitReply: PromiseWithResolvers<unknown>;

  beforeEach(() => {
    waitReply = Promise.withResolvers();
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === "connection_test_start") {
        const { draftId, draftVersion } = args as ConnectionTestDraft;
        return { draftId, draftVersion, runId: "rust-1" };
      }
      if (command === "connection_capabilities") return { storedAuth: false };
      if (command === "connection_test_wait") return waitReply.promise;
      // connection_save는 끝나지 않아 저장 중에 머문다.
      if (command === "connection_save") return new Promise(() => { });
      return null;
    });
  });
  afterEach(() => { vi.mocked(invoke).mockReset(); });

  async function unmount() {
    await act(async () => root.unmount());
    root = createRoot(host);
  }

  it("시험 중에 언마운트하면 실행을 회수한다", async () => {
    await render({ request: { target: s3Target, revision: 2 }, ...native() });
    await press("연결 시험");
    expect(host.querySelector('.editor-status [role="status"]')?.textContent).toBe("시험 중");
    await unmount();
    await vi.waitFor(() => expect(cancelled()).toEqual([
      ["connection_test_cancel", { run: { draftId: expect.any(String), draftVersion: 0, runId: "rust-1" } }],
    ]));
  });

  it("티켓 저장 중에 언마운트하면 실행을 회수한다", async () => {
    await render({ request: { target: s3Target, revision: 2 }, ...native() });
    await press("연결 시험");
    await act(async () => {
      const [, args] = vi.mocked(invoke).mock.calls.find(([command]) => command === "connection_test_wait")!;
      waitReply.resolve({ ...(args as { run: object }).run, sessionId: null });
    });
    expect(host.querySelector('.editor-status [role="status"]')?.textContent).toBe("시험 성공");
    await press("저장");
    expect(host.querySelector('.editor-status [role="status"]')?.textContent).toBe("저장 중");
    expect(cancelled()).toEqual([]);
    await unmount();
    await vi.waitFor(() => expect(cancelled()).toEqual([
      ["connection_test_cancel", { run: { draftId: expect.any(String), draftVersion: 0, runId: "rust-1" } }],
    ]));
  });
});

describe("저장된 비밀번호", () => {
  const target: SavedTarget = { id: "server", displayName: "서버", defaultMethod: "ssh", ssh: {
    host: "dev.example.test", port: 22, account: "deploy", transport: { kind: "direct" }, auth: { kind: "savedPassword" },
  } };
  const original = { targetId: "server", host: "dev.example.test", port: 22, account: "deploy" };
  const changed = { ...original, host: "new.example.test" };
  const passwordActions = () => ({
    passwordState: vi.fn(async () => ({ passwordSaved: true })),
    setPassword: vi.fn(async () => ({ passwordSaved: true })),
    deletePassword: vi.fn(async () => ({ passwordSaved: false })),
  });
  const capabilities = async () => ({ storedAuth: false, savedPassword: true });

  it("취소하면 이 창에서 바꾼 신원에 설정한 비밀번호만 지운다", async () => {
    const password = passwordActions();
    await render({ request: { target, revision: 1 }, password, capabilities });
    expect(password.passwordState).toHaveBeenCalledWith(original);
    expect(options("인증 방식")).toContain("저장된 비밀번호");
    await type("호스트", "new.example.test");
    await press("비밀번호 설정");
    expect(password.setPassword).toHaveBeenCalledWith(changed);
    await press("취소");
    expect(actions.onClose).toHaveBeenCalledWith(expect.objectContaining({ kind: "cancelled" }));
    expect(password.deletePassword.mock.calls).toEqual([[changed]]);
  });

  it("삭제 확인 창의 Escape는 확인 창만 닫는다", async () => {
    const password = passwordActions();
    await render({ request: { target, revision: 1 }, password, capabilities });
    await press("비밀번호 삭제");
    const confirm = host.querySelector<HTMLDialogElement>("dialog.delete-dialog")!;
    await act(async () => { confirm.dispatchEvent(new Event("cancel", { cancelable: true })); });
    expect(host.querySelector("dialog.delete-dialog")).toBeNull();
    expect(host.querySelector("dialog.session-editor")).not.toBeNull();
    expect(actions.onClose).not.toHaveBeenCalled();
    expect(password.deletePassword).not.toHaveBeenCalled();
  });

  it("저장하면 저장한 신원의 비밀번호는 남기고 비밀번호 없이 초안을 보낸다", async () => {
    const password = passwordActions();
    await render({ request: { target, revision: 1 }, password, capabilities });
    await type("호스트", "new.example.test");
    await press("비밀번호 설정");
    await press("저장");
    expect(actions.saveTarget).toHaveBeenCalledWith({ version: 2, targetRevision: 1, target: { ...target, ssh: { ...target.ssh, host: "new.example.test" } } });
    expect(actions.onClose).toHaveBeenCalledWith(expect.objectContaining({ kind: "saved" }));
    expect(password.deletePassword).not.toHaveBeenCalled();
  });
});
describe("손 입력 줄이기", () => {
  const ITEM = "21eb36c3-234d-439d-9e1f-1d3cc5ba8125";
  const target: SavedTarget = { id: "server", displayName: "서버", defaultMethod: "ssh", ssh: {
    host: "dev.example.test", port: 22, account: "deploy", transport: { kind: "direct" }, auth: { kind: "savedPassword" },
  } };
  const identity = { targetId: "server", host: "dev.example.test", port: 22, account: "deploy" };
  const capabilities = async () => ({ storedAuth: false, savedPassword: true });

  it("호스트 칸에 붙여 넣은 계정@호스트:포트를 세 칸에 나눠 채운다", async () => {
    await render({ request: { target, revision: 1 } });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", { value: { getData: () => "admin@10.0.0.5:2222" } });
    // 기존 값 중간에 붙여 넣으면 나누지 않는다.
    (control("호스트") as HTMLInputElement).setSelectionRange(3, 3);
    await act(async () => { control("호스트")!.dispatchEvent(paste); });
    expect(paste.defaultPrevented).toBe(false);
    (control("호스트") as HTMLInputElement).select();
    await act(async () => { control("호스트")!.dispatchEvent(paste); });
    expect(paste.defaultPrevented).toBe(true);
    expect([control("호스트")!.value, control("포트")!.value, control("계정")!.value]).toEqual(["10.0.0.5", "2222", "admin"]);
  });

  it("비밀번호가 든 주소는 어느 칸에도 넣지 않고 호스트 칸에 오류를 보인다", async () => {
    await render({ request: { target, revision: 1 } });
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(paste, "clipboardData", { value: { getData: () => "admin:Secret123@10.0.0.5:2222" } });
    await act(async () => { control("호스트")!.dispatchEvent(paste); });
    expect(paste.defaultPrevented).toBe(true);
    expect([control("호스트")!.value, control("포트")!.value, control("계정")!.value]).toEqual(["dev.example.test", "22", "deploy"]);
    expect(errorOf("호스트")).toBe("비밀번호가 든 주소");
    expect(host.innerHTML).not.toContain("Secret123");
    const account = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(account, "clipboardData", { value: { getData: () => "ssh admin:Secret 123@10.0.0.5" } });
    await act(async () => { control("계정")!.dispatchEvent(account); });
    expect(account.defaultPrevented).toBe(true);
    expect(errorOf("계정")).toBe("비밀번호가 든 주소");
  });

  const vaultActions = () => ({
    passwordState: vi.fn(async () => ({ passwordSaved: false })),
    setPassword: vi.fn(async () => ({ passwordSaved: true })),
    deletePassword: vi.fn(async () => ({ passwordSaved: false })),
    vaultSearch: vi.fn(async () => []),
    vaultImport: vi.fn(async () => true),
    vaultClose: vi.fn(async () => null),
  });

  it("검색 칸을 닫으면 금고를 잠그고 결과 없음은 상태로 보인다", async () => {
    const password = vaultActions();
    await render({ request: { target, revision: 1 }, password, capabilities });
    await press("금고에서 가져오기");
    await press("검색");
    expect(host.querySelector('[role="status"]')?.textContent).toBe("결과 없음");
    expect(password.vaultClose).not.toHaveBeenCalled();
    await press("닫기");
    expect(password.vaultClose).toHaveBeenCalledTimes(1);
    expect(host.querySelector('input[aria-label="금고 검색"]')).toBeNull();
  });

  it("검색 칸이 열린 채 편집 창이 사라지면 금고를 잠근다", async () => {
    const password = vaultActions();
    await render({ request: { target, revision: 1 }, password, capabilities });
    await press("금고에서 가져오기");
    expect(password.vaultClose).not.toHaveBeenCalled();
    await act(async () => root.render(<></>));
    expect(password.vaultClose).toHaveBeenCalledTimes(1);
  });

  it("OS 저장소가 없는 빌드에서는 금고 버튼이 없다", async () => {
    await render({ request: { target, revision: 1 }, password: vaultActions(), capabilities: async () => ({ storedAuth: false, savedPassword: false }) });
    expect(button("금고에서 가져오기")).toBeUndefined();
  });

  it("금고에서 고른 항목을 가져오고 항목 ID를 설정에 남긴 뒤 금고를 잠근다", async () => {
    const password = {
      passwordState: vi.fn(async () => ({ passwordSaved: false })),
      setPassword: vi.fn(async () => ({ passwordSaved: true })),
      deletePassword: vi.fn(async () => ({ passwordSaved: false })),
      vaultSearch: vi.fn(async () => [{ id: ITEM, name: "dev 서버", username: "deploy" }]),
      vaultImport: vi.fn(async () => true),
      vaultClose: vi.fn(async () => null),
    };
    vi.mocked(invoke).mockImplementation(async command => command === "settings_update"
      ? { settings: { profiles: { server: { vaultItem: ITEM } } } } : undefined);
    await render({ request: { target, revision: 1 }, password, capabilities });
    expect(button("금고에서 다시 가져오기")).toBeUndefined();
    await press("금고에서 가져오기");
    const search = host.querySelector<HTMLInputElement>('input[aria-label="금고 검색"]')!;
    expect(search.value).toBe("dev.example.test");
    await press("검색");
    expect(password.vaultSearch).toHaveBeenCalledWith("dev.example.test", "bitwarden");
    const provider = host.querySelector<HTMLSelectElement>('select[aria-label="금고"]')!;
    await act(async () => {
      provider.value = "1password";
      provider.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(button("dev 서버 · deploy")).toBeUndefined();
    await press("검색");
    expect(password.vaultSearch).toHaveBeenLastCalledWith("dev.example.test", "1password");
    await press("dev 서버 · deploy");
    expect(password.vaultImport).toHaveBeenCalledWith(identity, ITEM, false);
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("settings_update", { patch: { profiles: { server: { vaultItem: ITEM } } } });
    expect(password.vaultClose).toHaveBeenCalledTimes(1);
    expect(host.querySelector('input[aria-label="금고 검색"]')).toBeNull();
    expect(host.querySelector(".password-status output")?.textContent).toBe("저장됨");
    await press("금고에서 다시 가져오기");
    expect(password.vaultImport).toHaveBeenLastCalledWith(identity, ITEM, true);
  });
});
