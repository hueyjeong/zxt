// @vitest-environment jsdom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { failureText, rankNodes, SsmSelectionView } from "./SsmSelectionView";
import { ssmFailures, useSsmSelection, type SsmDiscovery, type SsmInventory, type SsmOnlineNode, type SsmResult } from "./ssm";
import { createSsmDiscovery } from "./ssmDiscovery";

const invokeSsm = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeSsm }));

const east = "us-east-1";
const alpha = { name: "alpha", kind: "sso" } as const;
const external = [
  { name: "keys", kind: "static" }, { name: "process", kind: "process" }, { name: "role", kind: "role" },
] as const;
const west = "us-west-2";
const one = { instanceId: "i-00000001", name: "공용" };
const two = { instanceId: "i-00000002", name: "공용" };
const inventory = (nodes: readonly SsmOnlineNode[]) => ok<SsmInventory>({ caller: null, nodes });
let host: HTMLDivElement;
let root: Root;

function discovery() {
  return {
    listProfiles: vi.fn<SsmDiscovery["listProfiles"]>().mockResolvedValue(ok([alpha, { name: "beta", kind: "login" }])),
    firstLogin: vi.fn<SsmDiscovery["firstLogin"]>().mockResolvedValue(ok(undefined)),
    openInstallGuide: vi.fn<SsmDiscovery["openInstallGuide"]>().mockResolvedValue(ok(undefined)),
    configuredRegion: vi.fn<SsmDiscovery["configuredRegion"]>().mockResolvedValue(ok(east)),
    listOnlineNodes: vi.fn<SsmDiscovery["listOnlineNodes"]>().mockResolvedValue(inventory([one, two])),
    relogin: vi.fn<SsmDiscovery["relogin"]>().mockResolvedValue(ok(undefined)),
  } satisfies SsmDiscovery;
}

function ok<T>(value: T): SsmResult<T> {
  return { ok: true, value };
}

async function render(adapter: SsmDiscovery) {
  function Fixture() {
    const state = useSsmSelection(adapter);
    return createElement("div", null, createElement(SsmSelectionView, { state }),
      createElement("output", { "aria-label": "마법사에 전달할 대상" }, JSON.stringify(state.selection)));
  }
  await act(async () => root.render(createElement(Fixture)));
}

function field(label: string) {
  const select = Array.from(host.querySelectorAll("label"))
    .find((item) => item.firstChild?.textContent?.trim() === label)?.querySelector("select");
  if (!select) throw new Error(`선택 항목 없음: ${label}`);
  return select;
}

function regionField() {
  const input = host.querySelector("label input");
  if (!(input instanceof HTMLInputElement)) throw new Error("리전 입력 없음");
  return input;
}

function button(text: string) {
  return [...host.querySelectorAll("button")].find((item) => item.textContent === text);
}

function reloginButton() {
  return button("다시 로그인");
}

function nodeRadios() {
  return [...host.querySelectorAll<HTMLInputElement>('[role="radiogroup"] input[type="radio"]')];
}

function nodeRows() {
  return [...host.querySelectorAll('[role="radiogroup"] label')].map((label) => [...label.querySelectorAll("span")].map((span) => span.textContent));
}

async function choose(label: string, value: string) {
  if (label === "리전") {
    const input = regionField();
    expect(input.disabled).toBe(false);
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const apply = [...host.querySelectorAll("button")].find((button) => button.textContent === "리전 적용");
    expect(apply?.disabled).toBe(false);
    await act(async () => apply?.click());
    return;
  }
  if (label === "온라인 노드") {
    const radio = nodeRadios().find((item) => item.value === value);
    expect(radio?.disabled).toBe(false);
    await act(async () => radio?.click());
    return;
  }
  const control = field(label);
  expect(control.disabled).toBe(false);
  await act(async () => {
    control.value = value;
    control.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

function status() { return host.querySelector('[role="status"]')?.textContent; }
function error() { return host.querySelector('[role="alert"]')?.textContent; }
function selected() { return JSON.parse(host.querySelector("output")?.textContent ?? "null"); }

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

describe("SSM 선택", () => {
  it("이전 프로필의 기본 리전과 이전 리전의 노드 응답을 버린다", async () => {
    const oldRegion = Promise.withResolvers<SsmResult<string | null>>();
    const oldNodes = Promise.withResolvers<SsmResult<SsmInventory>>();
    const adapter = discovery();
    adapter.configuredRegion.mockReturnValueOnce(oldRegion.promise);
    adapter.listOnlineNodes.mockReturnValueOnce(oldNodes.promise).mockResolvedValueOnce(inventory([two]));
    await render(adapter);
    await choose("프로필", "alpha");
    expect(status()).toBe("기본 리전 조회 중");
    await choose("프로필", "beta");
    expect(status()).toBe("온라인 노드 조회 중");
    await choose("리전", west);
    await act(async () => {
      oldRegion.resolve(ok("eu-west-1"));
      oldNodes.resolve(inventory([one]));
    });
    expect(adapter.configuredRegion.mock.calls.map(([profile]) => profile)).toEqual(["alpha", "beta"]);
    expect(adapter.configuredRegion.mock.calls[0][1].aborted).toBe(true);
    expect(adapter.listOnlineNodes.mock.calls.map(([scope]) => scope)).toEqual([
      { profile: "beta", region: east }, { profile: "beta", region: west },
    ]);
    expect(adapter.listOnlineNodes.mock.calls[0][1].aborted).toBe(true);
    expect(regionField().value).toBe(west);
    expect(nodeRadios().map((radio) => radio.value)).toEqual([two.instanceId]);
  });

  it("기본 리전이 없으면 수동 선택을 기다리고 동명 노드를 ID와 조회 범위로 구별한다", async () => {
    const adapter = discovery();
    adapter.configuredRegion.mockResolvedValueOnce(ok(null));
    await render(adapter);
    await choose("프로필", "alpha");
    expect(status()).toBe("선택된 리전 없음");
    expect(adapter.listOnlineNodes).not.toHaveBeenCalled();
    await choose("리전", west);
    expect(nodeRows()).toEqual([["공용", one.instanceId], ["공용", two.instanceId]]);
    expect(selected()).toBeNull();
    await choose("온라인 노드", two.instanceId);
    expect(selected()).toEqual({ profile: "alpha", region: west, instanceId: two.instanceId });
    await choose("리전", east);
    expect(selected()).toBeNull();
    await choose("온라인 노드", one.instanceId);
    expect(selected()).toEqual({ profile: "alpha", region: east, instanceId: one.instanceId });
    await choose("프로필", "beta");
    expect(selected()).toBeNull();
  });

  it("만료에서 사용자가 재로그인한 뒤 같은 프로필과 수동 리전으로 다시 조회한다", async () => {
    const login = Promise.withResolvers<SsmResult<void>>();
    const adapter = discovery();
    adapter.configuredRegion.mockResolvedValueOnce(ok(null));
    adapter.listOnlineNodes.mockResolvedValueOnce({ ok: false, error: "SsoLoginRequired" });
    adapter.relogin.mockReturnValueOnce(login.promise);
    await render(adapter);
    await choose("프로필", "alpha");
    await choose("리전", west);
    expect(error()).toBe("alpha: AWS 로그인 만료");
    expect(adapter.relogin).not.toHaveBeenCalled();
    const button = reloginButton();
    expect(button?.textContent).toBe("다시 로그인");
    await act(async () => { button?.click(); button?.click(); });
    expect(status()).toBe("alpha: AWS 재로그인 중");
    expect(adapter.relogin.mock.calls.map(([scope, cause]) => [scope, cause])).toEqual([
      [{ profile: "alpha", region: west }, "SsoLoginRequired"],
    ]);
    expect(adapter.listOnlineNodes).toHaveBeenCalledTimes(1);
    await act(async () => login.resolve(ok(undefined)));
    expect(adapter.listOnlineNodes.mock.calls.map(([scope]) => scope)).toEqual([
      { profile: "alpha", region: west }, { profile: "alpha", region: west },
    ]);
    expect(adapter.configuredRegion).toHaveBeenCalledTimes(1);
    expect(error()).toBeUndefined();
    await choose("온라인 노드", one.instanceId);
    expect(selected()).toEqual({ profile: "alpha", region: west, instanceId: one.instanceId });
  });

  it("재로그인 중 범위를 바꾸면 예전 프로필의 재조회를 막는다", async () => {
    const login = Promise.withResolvers<SsmResult<void>>();
    const adapter = discovery();
    adapter.listOnlineNodes.mockResolvedValueOnce({ ok: false, error: "SsoLoginRequired" });
    adapter.relogin.mockReturnValueOnce(login.promise);
    await render(adapter);
    await choose("프로필", "alpha");
    await act(async () => reloginButton()?.click());
    await choose("프로필", "beta");
    await act(async () => login.resolve(ok(undefined)));
    expect(adapter.relogin.mock.calls[0][2].aborted).toBe(true);
    expect(adapter.listOnlineNodes.mock.calls.map(([scope]) => scope)).toEqual([
      { profile: "alpha", region: east }, { profile: "beta", region: east },
    ]);
    await choose("온라인 노드", two.instanceId);
    expect(selected()).toEqual({ profile: "beta", region: east, instanceId: two.instanceId });
  });

  it("빈 목록, IAM 거부, 플러그인 누락, 미분류 오류를 구별하고 자동 복구를 시작하지 않는다", async () => {
    const adapter = discovery();
    adapter.listOnlineNodes.mockResolvedValueOnce(inventory([]))
      .mockResolvedValueOnce({ ok: false, error: "AccessDenied" })
      .mockResolvedValueOnce({ ok: false, error: "PluginMissing" })
      .mockRejectedValueOnce(new Error("unexpected"));
    await render(adapter);
    await choose("프로필", "alpha");
    expect(status()).toBe("온라인 노드 없음");
    expect(error()).toBeUndefined();
    expect(nodeRadios()).toEqual([]);
    expect(host.querySelector<HTMLInputElement>('input[type="search"]')?.disabled).toBe(true);
    expect(adapter.listOnlineNodes).toHaveBeenCalledTimes(1);
    await choose("리전", west);
    expect(error()).toBe("alpha: IAM 권한 거부");
    expect(status()).toBeUndefined();
    expect(reloginButton()).toBeUndefined();
    await choose("리전", east);
    expect(error()).toBe("alpha: Session Manager 플러그인 없음");
    expect(reloginButton()).toBeUndefined();
    await choose("리전", west);
    expect(error()).toBe("alpha: 분류되지 않은 오류");
    expect(reloginButton()).toBeUndefined();
    expect(adapter.listOnlineNodes.mock.calls.map(([scope]) => scope.region)).toEqual([east, west, east, west]);
    expect(adapter.relogin).not.toHaveBeenCalled();
    expect(selected()).toBeNull();
  });

  it("오류 코드마다 다른 문구와 표의 동작 버튼을 둔다", async () => {
    expect(new Set(Object.values(failureText)).size).toBe(ssmFailures.length);
    expect(ssmFailures.filter((code) => failureText[code] === "분류되지 않은 오류")).toEqual(["Unknown"]);
    const guide = (code: string) => code === "PluginMissing" ? "plugin"
      : ["AwsCliMissing", "AwsCliNotV2", "AwsCliUpgradeRequired"].includes(code) ? "awsCli" : null;
    const action = (code: string) => code === "SsoLoginRequired" || code === "CredentialsExpired" ? "다시 로그인"
      : guide(code) ? "설치 안내 열기"
        : code === "InvalidRegion" ? "리전 입력"
          : code === "CallerChanged" || code === "InteractiveRequired" ? "프로필 다시 선택" : "다시 시도";
    for (const code of ssmFailures) {
      const adapter = discovery();
      adapter.listOnlineNodes.mockResolvedValueOnce({ ok: false, error: code });
      await render(adapter);
      await choose("프로필", "alpha");
      expect(error()).toBe(`alpha: ${failureText[code]}`);
      expect([...host.querySelectorAll("button")].map((item) => item.textContent).filter((text) => text !== "리전 적용"))
        .toEqual([action(code)]);
      await act(async () => button(action(code))?.click());
      if (code === "InvalidRegion") expect(document.activeElement).toBe(regionField());
      else if (action(code) === "프로필 다시 선택") expect(document.activeElement).toBe(field("프로필"));
      else if (guide(code)) expect(adapter.openInstallGuide.mock.calls.map(([value]) => value)).toEqual([guide(code)]);
      else if (action(code) === "다시 시도") expect(adapter.listOnlineNodes).toHaveBeenCalledTimes(2);
      else expect(adapter.relogin.mock.calls[0][1]).toBe(code);
      await act(async () => root.render(null));
    }
  });

  it("프로필이 없으면 리전을 받아 AWS 로그인을 실행하고 만든 프로필로 노드 목록까지 이어 간다", async () => {
    const adapter = discovery();
    const login = Promise.withResolvers<SsmResult<void>>();
    adapter.listProfiles.mockResolvedValueOnce(ok([])).mockResolvedValueOnce(ok([{ name: "default", kind: "login" }]));
    adapter.configuredRegion.mockResolvedValueOnce(ok(west));
    adapter.firstLogin.mockReturnValueOnce(login.promise);
    await render(adapter);
    expect(status()).toBe("AWS 프로필 없음");
    expect(button("AWS 로그인")?.disabled).toBe(true);
    expect(button("리전 적용")).toBeUndefined();
    const input = regionField();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, west);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => { button("AWS 로그인")?.click(); button("AWS 로그인")?.click(); });
    expect(status()).toBe("AWS 로그인 중");
    expect(adapter.firstLogin.mock.calls.map(([region]) => region)).toEqual([west]);
    await act(async () => login.resolve(ok(undefined)));
    expect(adapter.listProfiles).toHaveBeenCalledTimes(2);
    expect(field("프로필").value).toBe("default");
    expect(field("프로필").selectedOptions[0].textContent).toBe("default (aws login)");
    expect(adapter.listOnlineNodes.mock.calls.map(([scope]) => scope)).toEqual([{ profile: "default", region: west }]);
    expect(nodeRadios()).toHaveLength(2);
  });

  it("첫 로그인을 취소하고, 로그인 뒤 목록 읽기가 실패해도 다시 시도에서 만든 프로필을 고른다", async () => {
    const adapter = discovery();
    const pending = Promise.withResolvers<SsmResult<void>>();
    adapter.listProfiles.mockResolvedValueOnce(ok([]))
      .mockResolvedValueOnce({ ok: false, error: "TimedOut" })
      .mockResolvedValueOnce(ok([{ name: "default", kind: "login" }]));
    adapter.firstLogin.mockReturnValueOnce(pending.promise);
    await render(adapter);
    const input = regionField();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, west);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("AWS 로그인")?.click());
    await act(async () => button("취소")?.click());
    expect(adapter.firstLogin.mock.calls[0][1].aborted).toBe(true);
    expect(status()).toBe("AWS 프로필 없음");
    await act(async () => button("AWS 로그인")?.click());
    expect(adapter.firstLogin).toHaveBeenCalledTimes(2);
    expect(error()).toBe("프로필 조회: 시간 초과");
    await act(async () => button("다시 시도")?.click());
    expect(field("프로필").value).toBe("default");
    expect(adapter.configuredRegion.mock.calls.map(([profile]) => profile)).toEqual(["default"]);
  });

  it("설치 안내를 열지 못하면 버튼 옆에 오류를 보인다", async () => {
    const adapter = discovery();
    adapter.listOnlineNodes.mockResolvedValueOnce({ ok: false, error: "PluginMissing" });
    adapter.openInstallGuide.mockResolvedValueOnce({ ok: false, error: "Unknown" }).mockResolvedValueOnce(ok(undefined));
    await render(adapter);
    await choose("프로필", "alpha");
    await act(async () => button("설치 안내 열기")?.click());
    expect([...host.querySelectorAll('[role="alert"]')].map((item) => item.textContent))
      .toEqual(["alpha: Session Manager 플러그인 없음", "설치 안내 열기 실패: 분류되지 않은 오류"]);
    await act(async () => button("설치 안내 열기")?.click());
    expect(host.querySelectorAll('[role="alert"]')).toHaveLength(1);
  });

  it("첫 로그인이 실패하면 오류와 함께 로그인 버튼을 남긴다", async () => {
    const adapter = discovery();
    adapter.listProfiles.mockResolvedValueOnce(ok([]));
    adapter.firstLogin.mockResolvedValueOnce({ ok: false, error: "AwsCliUpgradeRequired" });
    await render(adapter);
    const input = regionField();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, east);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => button("AWS 로그인")?.click());
    expect(error()).toBe("AWS 로그인: AWS CLI 업그레이드 필요");
    expect(button("AWS 로그인")?.disabled).toBe(false);
    await act(async () => button("설치 안내 열기")?.click());
    expect(adapter.openInstallGuide.mock.calls.map(([guide]) => guide)).toEqual(["awsCli"]);
  });

  it("프로필 조회 실패에서 다시 시도하면 목록을 다시 읽는다", async () => {
    const adapter = discovery();
    adapter.listProfiles.mockResolvedValueOnce({ ok: false, error: "TimedOut" });
    await render(adapter);
    expect(error()).toBe("프로필 조회: 시간 초과");
    await act(async () => button("다시 시도")?.click());
    expect(adapter.listProfiles).toHaveBeenCalledTimes(2);
    expect(error()).toBeUndefined();
    await choose("프로필", "beta");
  });

  it("노드를 이름순으로 두고 이름, ID, IP, 플랫폼으로 검색한다", async () => {
    const nodes = [
      { instanceId: "i-00000003", name: "web", ip: "10.0.0.3", platform: "Amazon Linux" },
      { instanceId: "i-00000001", name: "batch", ip: "10.0.0.1", platform: "Ubuntu" },
      { instanceId: "i-00000002", ip: "10.0.0.2", platform: "Microsoft Windows Server 2022" },
    ];
    expect(rankNodes(nodes, "").map((node) => node.instanceId)).toEqual(["i-00000001", "i-00000002", "i-00000003"]);
    expect(rankNodes(nodes, "windows").map((node) => node.instanceId)).toEqual(["i-00000002"]);
    expect(rankNodes(nodes, "10.0.0.3").map((node) => node.instanceId)).toEqual(["i-00000003"]);
    expect(rankNodes(nodes, "0001")[0].instanceId).toBe("i-00000001");
    const adapter = discovery();
    adapter.listOnlineNodes.mockResolvedValueOnce(inventory(nodes));
    await render(adapter);
    await choose("프로필", "alpha");
    expect(nodeRows()).toEqual([
      ["batch", "i-00000001", "10.0.0.1", "Ubuntu"],
      ["i-00000002", "10.0.0.2", "Microsoft Windows Server 2022"],
      ["web", "i-00000003", "10.0.0.3", "Amazon Linux"],
    ]);
    const search = host.querySelector<HTMLInputElement>('input[type="search"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "web");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(nodeRadios().map((radio) => radio.value)).toEqual(["i-00000003"]);
    await choose("온라인 노드", "i-00000003");
    expect(selected()).toEqual({ profile: "alpha", region: east, instanceId: "i-00000003" });
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "batch");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(nodeRadios().map((radio) => [radio.value, radio.checked])).toEqual([["i-00000001", false], ["i-00000003", true]]);
    expect(host.querySelector("datalist")?.querySelector(`option[value="${east}"]`)).not.toBeNull();
  });
});

describe("SSM 검색 IPC", () => {
  beforeEach(() => { invokeSsm.mockReset(); });
  afterEach(() => { delete window.__ZXT_SSM_DOCUMENT__; });

  it("문서 또는 ID가 나오기 전 취소를 처리하고 작업마다 문서 값을 고정한다", async () => {
    const adapter = createSsmDiscovery();
    const waiting = new AbortController();
    const ready = new AbortController();
    const abandoned = adapter.listProfiles(waiting.signal);
    const pending = adapter.configuredRegion("alpha", ready.signal);
    expect(invokeSsm).not.toHaveBeenCalled();
    waiting.abort();
    await expect(abandoned).resolves.toEqual({ ok: false, error: "Unknown" });

    const reserved = Promise.withResolvers<string>();
    invokeSsm.mockReturnValueOnce(reserved.promise).mockResolvedValueOnce(null);
    window.__ZXT_SSM_DOCUMENT__ = "old-document";
    window.dispatchEvent(new Event("zxt:ssm-document"));
    await Promise.resolve();
    expect(invokeSsm.mock.calls).toEqual([["ssm_discovery", { document: "old-document", request: { action: "reserve" } }]]);
    window.__ZXT_SSM_DOCUMENT__ = "new-document";
    ready.abort();
    reserved.resolve("15");
    await expect(pending).resolves.toEqual({ ok: false, error: "Unknown" });
    expect(invokeSsm.mock.calls).toEqual([
      ["ssm_discovery", { document: "old-document", request: { action: "reserve" } }],
      ["ssm_discovery", { document: "old-document", request: { action: "cancel", requestId: "15" } }],
    ]);
  });

  it("늦은 만료 응답에는 재로그인 권한이 없고 구조적 오류 코드만 구별한다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    const adapter = createSsmDiscovery();
    const scope = { profile: "alpha", region: east };
    const controller = new AbortController();
    const running = Promise.withResolvers<never>();
    invokeSsm.mockResolvedValueOnce("1").mockReturnValueOnce(running.promise).mockResolvedValueOnce(null);
    const pending = adapter.listOnlineNodes(scope, controller.signal);
    await Promise.resolve();
    await Promise.resolve();
    controller.abort();
    running.reject({ code: "SsoLoginRequired" });
    await expect(pending).resolves.toEqual({ ok: false, error: "Unknown" });
    await expect(adapter.relogin(scope, "SsoLoginRequired", new AbortController().signal))
      .resolves.toEqual({ ok: false, error: "Unknown" });
    expect(invokeSsm.mock.calls.map(([, args]) => args.request)).toEqual([
      { action: "reserve" }, { action: "run", requestId: "1", operation: { kind: "listOnlineNodes", ...scope } },
      { action: "cancel", requestId: "1" },
    ]);
    for (const [id, rejection, error] of [
      ["2", { code: "AccessDenied" }, "AccessDenied"],
      ["3", { code: "PluginMissing" }, "PluginMissing"],
      ["4", "SsoLoginRequired", "Unknown"],
      ["5", { code: "InvalidRegion" }, "InvalidRegion"],
      ["6", { code: "AwsCliUpgradeRequired" }, "AwsCliUpgradeRequired"],
      ["7", { code: "NotACode" }, "Unknown"],
    ] as const) {
      invokeSsm.mockResolvedValueOnce(id).mockRejectedValueOnce(rejection);
      await expect(adapter.listOnlineNodes(scope, new AbortController().signal)).resolves.toEqual({ ok: false, error });
    }
  });

  it("자격 증명 만료도 같은 조회 ID로 재로그인하고 노드의 IP와 플랫폼을 받는다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    const adapter = createSsmDiscovery();
    const scope = { profile: "alpha", region: east };
    const node = { instanceId: "i-00000001", name: "web", ip: "10.0.0.1", platform: "Ubuntu" };
    invokeSsm.mockResolvedValueOnce("1").mockRejectedValueOnce({ code: "CredentialsExpired" }).mockResolvedValueOnce(null)
      .mockResolvedValueOnce("2").mockResolvedValueOnce({ caller: null, nodes: [node] })
      .mockResolvedValueOnce("3").mockResolvedValueOnce({ caller: null, nodes: [{ instanceId: "i-00000002", ip: 10 }] })
      .mockResolvedValueOnce("4").mockResolvedValueOnce([node])
      .mockResolvedValueOnce("5").mockResolvedValueOnce({ caller: { account: 123456789012, arn: "arn" }, nodes: [node] });
    await expect(adapter.listOnlineNodes(scope, new AbortController().signal)).resolves.toEqual({ ok: false, error: "CredentialsExpired" });
    await expect(adapter.relogin(scope, "CredentialsExpired", new AbortController().signal)).resolves.toEqual({ ok: true, value: undefined });
    await expect(adapter.listOnlineNodes(scope, new AbortController().signal)).resolves.toEqual({ ok: true, value: { caller: null, nodes: [node] } });
    for (let attempt = 0; attempt < 3; attempt += 1) {
      await expect(adapter.listOnlineNodes(scope, new AbortController().signal)).resolves.toEqual({ ok: false, error: "Unknown" });
    }
    expect(invokeSsm.mock.calls[2][1].request).toEqual({ action: "relogin", requestId: "1" });
  });

  it("구성 오류는 안내 문장 없이 표시하고 설치 안내는 종류 값만 보낸다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    invokeSsm.mockResolvedValueOnce("1").mockRejectedValueOnce({ code: "InvalidConfiguration" });
    await render(createSsmDiscovery());
    expect(error()).toBe("프로필 조회: AWS 구성 또는 설치 오류");
    expect(reloginButton()).toBeUndefined();
    invokeSsm.mockResolvedValueOnce("2").mockResolvedValueOnce(null);
    await expect(createSsmDiscovery().openInstallGuide("plugin", new AbortController().signal)).resolves.toEqual({ ok: true, value: undefined });
    expect(invokeSsm.mock.lastCall?.[1].request).toEqual({ action: "run", requestId: "2", operation: { kind: "installGuide", guide: "plugin" } });
  });

  it("프로필 목록의 종류를 검증하고 첫 로그인은 리전만 보낸다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    const adapter = createSsmDiscovery();
    const signal = new AbortController().signal;
    invokeSsm.mockResolvedValueOnce("1").mockResolvedValueOnce([alpha])
      .mockResolvedValueOnce("2").mockResolvedValueOnce(["alpha"])
      .mockResolvedValueOnce("3").mockResolvedValueOnce([{ name: "alpha", kind: "token" }])
      .mockResolvedValueOnce("4").mockResolvedValueOnce(null)
      .mockResolvedValueOnce("5").mockResolvedValueOnce(external);
    await expect(adapter.listProfiles(signal)).resolves.toEqual({ ok: true, value: [alpha] });
    await expect(adapter.listProfiles(signal)).resolves.toEqual({ ok: false, error: "Unknown" });
    await expect(adapter.listProfiles(signal)).resolves.toEqual({ ok: false, error: "Unknown" });
    await expect(adapter.firstLogin(west, signal)).resolves.toEqual({ ok: true, value: undefined });
    expect(invokeSsm.mock.lastCall?.[1].request).toEqual({ action: "run", requestId: "4", operation: { kind: "firstLogin", region: west } });
    await expect(adapter.listProfiles(signal)).resolves.toEqual({ ok: true, value: external });
  });

  it("정적 키·credential_process·역할 프로필을 종류와 함께 보이고 STS 계정과 ARN을 표시한다", async () => {
    const adapter = discovery();
    adapter.listProfiles.mockResolvedValueOnce(ok(external));
    const caller = { account: "123456789012", arn: "arn:aws:iam::123456789012:user/fixture" };
    adapter.listOnlineNodes.mockResolvedValueOnce(ok({ caller, nodes: [one] }));
    await render(adapter);
    expect([...field("프로필").querySelectorAll("option")].map((option) => option.textContent))
      .toEqual(["프로필 선택", "keys (액세스 키)", "process (credential_process)", "role (역할)"]);
    await choose("프로필", "keys");
    expect([...host.querySelectorAll(".ssm-caller dd")].map((item) => item.textContent)).toEqual([caller.account, caller.arn]);
    await choose("프로필", "role");
    expect(host.querySelector(".ssm-caller")).toBeNull();
  });

  it("화면에서 만료된 조회 ID만 한 번 사용하고 성공 뒤 새 ID로 동일 범위를 조회한다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    invokeSsm.mockResolvedValueOnce("1").mockResolvedValueOnce([alpha])
      .mockResolvedValueOnce("2").mockResolvedValueOnce(east)
      .mockResolvedValueOnce("3").mockRejectedValueOnce({ code: "SsoLoginRequired" })
      .mockResolvedValueOnce(null).mockResolvedValueOnce("4").mockResolvedValueOnce({ caller: null, nodes: [{ instanceId: one.instanceId }] });
    await render(createSsmDiscovery());
    await choose("프로필", "alpha");
    expect(error()).toBe("alpha: AWS 로그인 만료");
    const button = reloginButton();
    expect(button).toBeDefined();
    await act(async () => { button?.click(); button?.click(); });
    const operation = { kind: "listOnlineNodes", profile: "alpha", region: east };
    expect(invokeSsm.mock.calls.map(([, args]) => args.request)).toEqual([
      { action: "reserve" }, { action: "run", requestId: "1", operation: { kind: "listProfiles" } },
      { action: "reserve" }, { action: "run", requestId: "2", operation: { kind: "configuredRegion", profile: "alpha" } },
      { action: "reserve" }, { action: "run", requestId: "3", operation },
      { action: "relogin", requestId: "3" },
      { action: "reserve" }, { action: "run", requestId: "4", operation },
    ]);
    await choose("온라인 노드", one.instanceId);
    expect(selected()).toEqual({ profile: "alpha", region: east, instanceId: one.instanceId });
  });

  it("다른 범위 객체에서 만료 ID를 사용할 수 없고 실행 중 취소는 같은 ID에만 적용된다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    const adapter = createSsmDiscovery();
    const scope = { profile: "alpha", region: east };
    const lookup = new AbortController();
    const login = new AbortController();
    const running = Promise.withResolvers<null>();
    invokeSsm.mockResolvedValueOnce("7").mockRejectedValueOnce({ code: "SsoLoginRequired" })
      .mockReturnValueOnce(running.promise).mockResolvedValueOnce(null);
    await expect(adapter.listOnlineNodes(scope, lookup.signal)).resolves.toEqual({ ok: false, error: "SsoLoginRequired" });
    await expect(adapter.relogin({ ...scope }, "SsoLoginRequired", login.signal)).resolves.toEqual({ ok: false, error: "Unknown" });
    const pending = adapter.relogin(scope, "SsoLoginRequired", login.signal);
    lookup.abort();
    login.abort();
    running.resolve(null);
    await expect(pending).resolves.toEqual({ ok: false, error: "Unknown" });
    await expect(adapter.relogin(scope, "SsoLoginRequired", new AbortController().signal))
      .resolves.toEqual({ ok: false, error: "Unknown" });
    expect(invokeSsm.mock.calls.slice(2).map(([, args]) => args.request)).toEqual([
      { action: "relogin", requestId: "7" }, { action: "cancel", requestId: "7" },
    ]);
  });

  it("리전 전환과 마법사 닫기에서 사용하지 않은 만료 ID를 취소한다", async () => {
    window.__ZXT_SSM_DOCUMENT__ = "document";
    invokeSsm.mockResolvedValueOnce("1").mockResolvedValueOnce([alpha])
      .mockResolvedValueOnce("2").mockResolvedValueOnce(east)
      .mockResolvedValueOnce("3").mockRejectedValueOnce({ code: "SsoLoginRequired" })
      .mockResolvedValueOnce(null).mockResolvedValueOnce("4").mockRejectedValueOnce({ code: "SsoLoginRequired" })
      .mockResolvedValueOnce(null);
    await render(createSsmDiscovery());
    await choose("프로필", "alpha");
    expect(error()).toBe("alpha: AWS 로그인 만료");
    await choose("리전", west);
    expect(error()).toBe("alpha: AWS 로그인 만료");
    await act(async () => root.render(null));
    expect(invokeSsm.mock.calls.slice(6).map(([, args]) => args.request)).toEqual([
      { action: "cancel", requestId: "3" }, { action: "reserve" },
      { action: "run", requestId: "4", operation: { kind: "listOnlineNodes", profile: "alpha", region: west } },
      { action: "cancel", requestId: "4" },
    ]);
  });
});
