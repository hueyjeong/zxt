// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { SshFields } from "./SshFields";
import type { SshInput } from "../profiles";

const ssh: SshInput = {
  host: "dev.example.invalid",
  port: "2222",
  account: "deploy",
  hostKeyFingerprint: `SHA256:${"A".repeat(43)}`,
  transport: { kind: "direct" },
  auth: null,
};

function mount() {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = document.body.appendChild(document.createElement("div"));
  return { host, root: createRoot(host) };
}

it("저장 인증 가용 여부에 따라 저장 암호 선택을 막는다", () => {
  const { host, root } = mount();
  const render = (storedAuth: boolean) => act(() => {
    root.render(<SshFields ssh={ssh} edit={vi.fn()} storedAuth={storedAuth} error={() => undefined} touch={vi.fn()} />);
  });

  render(false);
  expect(host.querySelector<HTMLOptionElement>('option[value="storedPassword"]')?.disabled).toBe(true);
  render(true);
  expect(host.querySelector<HTMLOptionElement>('option[value="storedPassword"]')?.disabled).toBe(false);
  act(() => root.unmount());
});

it("연결 경로에서 AWS SSM 경유를 고르면 SSM 대상 선택을 기다리는 전송으로 바꾸고 노드 선택을 경로 아래에 둔다", () => {
  const { host, root } = mount();
  const edit = vi.fn();
  act(() => root.render(<SshFields ssh={ssh} edit={edit} storedAuth={false} error={() => undefined} touch={vi.fn()}
    ssm={<div data-testid="ssm" />} />));

  const labels = [...host.querySelectorAll("label")].map(label => label.firstChild?.textContent?.trim());
  expect(labels).toEqual(["호스트", "포트", "계정", "연결 경로", "인증 방식", "호스트 키 SHA256 지문 (선택)"]);
  const option = host.querySelector<HTMLOptionElement>('option[value="ssm"]');
  expect([...option!.parentElement!.querySelectorAll("option")].map(item => item.textContent)).toEqual(["직접 연결", "AWS SSM 경유"]);
  expect(host.querySelector('[data-testid="ssm"]')).toBeNull();
  const select = option!.parentElement as HTMLSelectElement;
  act(() => {
    select.value = "ssm";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(edit).toHaveBeenCalledWith({ transport: { kind: "ssm" } });
  act(() => root.render(<SshFields ssh={{ ...ssh, transport: { kind: "ssm" } }} edit={edit} storedAuth={false}
    error={field => field === "ssh.hostKeyFingerprint" ? "지문 형식 오류" : undefined} touch={vi.fn()} ssm={<div data-testid="ssm" />} />));
  expect(host.querySelector('[data-testid="ssm"]')).not.toBeNull();
  const fieldError = host.querySelector(".field-error");
  expect(fieldError?.textContent).toBe("지문 형식 오류");
  expect(host.querySelector('[role="alert"]')).toBeNull();
  const fingerprint = fieldError!.closest(".editor-field")!.querySelector("input")!;
  expect(fingerprint.getAttribute("aria-invalid")).toBe("true");
  expect(fingerprint.getAttribute("aria-describedby")).toBe(fieldError!.id);
  expect(host.querySelector('input:not([aria-invalid])[aria-describedby]')).toBeNull();
  act(() => root.unmount());
});

const identity = { targetId: "ssh-1", host: "dev.example.invalid", port: 2222, account: "deploy" };

function passwordActions(saved: boolean) {
  return {
    passwordState: vi.fn(async () => ({ passwordSaved: saved })),
    setPassword: vi.fn(async () => ({ passwordSaved: true })),
    deletePassword: vi.fn(async () => ({ passwordSaved: false })),
  };
}

function stubDialog() {
  Object.assign(HTMLDialogElement.prototype, {
    showModal(this: HTMLDialogElement) { this.setAttribute("open", ""); },
    close(this: HTMLDialogElement) { this.removeAttribute("open"); },
  });
}

const saved: SshInput = { ...ssh, auth: { kind: "savedPassword" } };
const status = (host: HTMLElement) => host.querySelector(".password-status output")?.textContent;
const iconButton = (host: HTMLElement, label: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!;

it("저장된 비밀번호는 OS 저장소가 있을 때만 고를 수 있다", () => {
  const { host, root } = mount();
  const edit = vi.fn();
  const render = (savedPassword: boolean) => act(() => {
    root.render(<SshFields ssh={ssh} edit={edit} storedAuth={false} savedPassword={savedPassword} error={() => undefined} touch={vi.fn()} />);
  });
  render(false);
  const option = host.querySelector<HTMLOptionElement>('option[value="savedPassword"]')!;
  expect(option.textContent).toBe("저장된 비밀번호");
  expect(option.disabled).toBe(true);
  render(true);
  expect(option.disabled).toBe(false);
  const select = option.parentElement as HTMLSelectElement;
  act(() => {
    select.value = "savedPassword";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(edit).toHaveBeenCalledWith({ auth: { kind: "savedPassword" } }, "ssh.auth");
  act(() => root.unmount());
});

it("저장된 신원의 상태를 읽고 삭제는 확인 창의 삭제를 누른 뒤에만 한다", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  stubDialog();
  const { host, root } = mount();
  const actions = passwordActions(true);
  await act(async () => root.render(<SshFields ssh={saved} edit={vi.fn()} storedAuth={false} savedPassword error={() => undefined}
    touch={vi.fn()} password={{ targetId: "ssh-1", saved: identity, actions }} />));
  expect(actions.passwordState).toHaveBeenCalledWith(identity);
  expect(status(host)).toBe("저장됨");
  expect(host.querySelector(".password-status")?.textContent).toBe("저장됨");

  await act(async () => { iconButton(host, "비밀번호 삭제").click(); });
  const dialog = host.querySelector("dialog")!;
  expect(dialog.querySelector("h2")?.textContent).toBe("deploy@dev.example.invalid:2222 비밀번호");
  expect([...dialog.querySelectorAll("button")].map(button => button.textContent)).toEqual(["삭제", "취소"]);
  expect(actions.deletePassword).not.toHaveBeenCalled();
  const press = (label: string) => act(async () => {
    [...host.querySelectorAll<HTMLButtonElement>("dialog button")].find(button => button.textContent === label)!.click();
  });
  await press("취소");
  expect(host.querySelector("dialog")).toBeNull();
  expect(actions.deletePassword).not.toHaveBeenCalled();
  await act(async () => { iconButton(host, "비밀번호 삭제").click(); });
  await press("삭제");
  expect(actions.deletePassword).toHaveBeenCalledWith(identity);
  expect(status(host)).toBe("없음");
  expect(iconButton(host, "비밀번호 삭제").disabled).toBe(true);
  await act(async () => root.unmount());
});

it("호스트·포트·계정을 바꾸면 없음이고 설정은 바뀐 신원으로 저장한다", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const { host, root } = mount();
  const actions = passwordActions(true);
  const onSet = vi.fn();
  const render = (input: SshInput) => act(async () => root.render(<SshFields ssh={input} edit={vi.fn()} storedAuth={false}
    savedPassword error={() => undefined} touch={vi.fn()} password={{ targetId: "ssh-1", saved: identity, actions, onSet }} />));
  await render(saved);
  expect(status(host)).toBe("저장됨");
  for (const change of [{ host: "other.example.invalid" }, { port: "22" }, { account: "root" }]) {
    await render({ ...saved, ...change });
    expect(status(host), JSON.stringify(change)).toBe("없음");
    expect(iconButton(host, "비밀번호 삭제").disabled).toBe(true);
  }
  await act(async () => { iconButton(host, "비밀번호 설정").click(); });
  const changed = { ...identity, account: "root" };
  expect(actions.setPassword).toHaveBeenCalledWith(changed);
  expect(onSet).toHaveBeenCalledWith(changed);
  expect(status(host)).toBe("저장됨");
  // 원래 신원으로 돌아오면 처음 읽은 상태를 쓰고 다시 조회하지 않는다.
  await render(saved);
  expect(status(host)).toBe("저장됨");
  expect(actions.passwordState).toHaveBeenCalledTimes(1);
  await render({ ...saved, port: "" });
  expect(iconButton(host, "비밀번호 설정").disabled).toBe(true);
  await act(async () => root.unmount());
});

it("설정이 쓰기에서 실패하면 없음과 실제 오류를 보인다", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const { host, root } = mount();
  const actions = passwordActions(true);
  actions.setPassword.mockRejectedValueOnce({ kind: "failed", message: "OS 자격 증명 저장소를 사용할 수 없습니다" });
  await act(async () => root.render(<SshFields ssh={saved} edit={vi.fn()} storedAuth={false} savedPassword error={() => undefined}
    touch={vi.fn()} password={{ targetId: "ssh-1", saved: identity, actions }} />));
  expect(status(host)).toBe("저장됨");
  await act(async () => { iconButton(host, "비밀번호 설정").click(); });
  expect(status(host)).toBe("없음");
  expect(host.querySelector(".field-error")?.textContent).toBe("OS 자격 증명 저장소를 사용할 수 없습니다");
  await act(async () => root.unmount());
});