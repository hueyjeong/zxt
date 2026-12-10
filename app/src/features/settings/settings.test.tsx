// @vitest-environment jsdom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Terminal } from "@xterm/xterm";
import { TerminalView } from "../terminal/TerminalView";
import type { LocalTerminalIpc } from "../terminal/session";
import { SettingsDialog } from "./SettingsDialog";
import { TERMINAL_DEFAULTS, terminalSettings, type RawSettings } from "./settings";

const mocks = vi.hoisted(() => {
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  return { invoke: vi.fn(), events: new Map<string, (event: { payload: unknown }) => void>(), terminals: [] as Terminal[] };
});
vi.mock("@tauri-apps/api/core", async original => ({ ...await original<object>(), isTauri: () => true, invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    mocks.events.set(name, handler);
    return () => {};
  }),
}));
vi.mock("@xterm/xterm", async original => {
  const xterm = await original<typeof import("@xterm/xterm")>();
  return {
    ...xterm,
    Terminal: class extends xterm.Terminal {
      constructor(...args: ConstructorParameters<typeof xterm.Terminal>) {
        super(...args);
        mocks.terminals.push(this);
      }
    },
  };
});

let file: RawSettings = {};
const changed = (settings: RawSettings, damaged?: string) =>
  act(async () => { mocks.events.get("settings-changed")?.({ payload: { settings, damaged } }); });

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  file = {};
  mocks.invoke.mockImplementation(async (command: string, args?: { patch: { terminal: RawSettings } }) => {
    if (command === "settings_get") return { settings: file };
    if (command === "settings_update") {
      const terminal = { ...file.terminal as RawSettings, ...args!.patch.terminal };
      for (const key of Object.keys(terminal)) if (terminal[key] === null) delete terminal[key];
      file = Object.keys(terminal).length ? { ...file, terminal } : {};
      return { settings: file };
    }
    throw new Error(command);
  });
});

afterEach(async () => {
  await changed({});
  document.body.replaceChildren();
  vi.unstubAllGlobals();
});

it("형식이나 범위가 맞지 않는 값은 기본값을 쓰고 맞는 값만 쓴다", () => {
  expect(terminalSettings({})).toEqual(TERMINAL_DEFAULTS);
  expect(terminalSettings({ terminal: { fontSize: 33, lineHeight: 0.5, cursorStyle: "box", cursorBlink: "yes", fontFamily: " " } }))
    .toEqual(TERMINAL_DEFAULTS);
  expect(terminalSettings({ terminal: [] })).toEqual(TERMINAL_DEFAULTS);
  expect(terminalSettings({ terminal: { fontSize: 18, lineHeight: 1.4, cursorStyle: "bar", cursorBlink: true, fontFamily: "Hack" } }))
    .toEqual({ fontSize: 18, lineHeight: 1.4, cursorStyle: "bar", cursorBlink: true, fontFamily: "Hack" });
});

it("설정이 바뀌면 열린 터미널의 옵션이 새 값이 되고 세션은 유지된 채 크기를 다시 맞춘다", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addListener() {}, removeListener() {} }));
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(800);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  const ipc: LocalTerminalIpc = {
    open: vi.fn<LocalTerminalIpc["open"]>().mockResolvedValue("local"), input: vi.fn().mockResolvedValue(undefined),
    start: vi.fn().mockResolvedValue(undefined), ack: vi.fn().mockResolvedValue(undefined),
    resize: vi.fn().mockResolvedValue(undefined), close: async () => null,
  };
  try {
    await act(async () => { root.render(<TerminalView active focusRequested={false} label="터미널" ipc={ipc} />); });
    const term = mocks.terminals[mocks.terminals.length - 1];
    expect(term.options.fontSize).toBe(14);

    await changed({ terminal: { fontSize: 18, cursorStyle: "bar" } });
    expect(term.options.fontSize).toBe(18);
    expect(term.options.cursorStyle).toBe("bar");
    expect(mocks.terminals[mocks.terminals.length - 1]).toBe(term);
    expect(ipc.open).toHaveBeenCalledTimes(1);

    await changed({});
    expect(term.options.fontSize).toBe(14);
    await changed({ theme: "zxt-light", profiles: { other: { appearance: { fontSize: 20 } } } });
    expect(term.options.theme?.background).toBe("#f7f9f8");
    expect(term.options.fontSize).toBe(14);
  } finally {
    await act(async () => { root.unmount(); });
    vi.restoreAllMocks();
  }
});

it("설정 화면은 크기를 Enter나 blur에서 저장하고, 범위 밖 값은 버리고, 기본값은 키를 지운다", async () => {
  const host = document.body.appendChild(document.createElement("div"));
  const root = createRoot(host);
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) { this.open = true; };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) { this.open = false; };
  try {
    await act(async () => { root.render(<SettingsDialog onClose={() => {}} />); });
    const size = host.querySelector<HTMLInputElement>('input[type="number"][max="32"]')!;
    const reset = host.querySelector<HTMLButtonElement>('button[aria-label="크기 기본값"]')!;
    expect(size.value).toBe("14");
    expect(reset.disabled).toBe(true);

    const type = (text: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(size, text);
      size.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const blur = () => act(async () => { size.dispatchEvent(new FocusEvent("focusout", { bubbles: true })); });
    const updates = () => mocks.invoke.mock.calls.filter(([command]) => command === "settings_update");

    await type("40");
    expect(size.getAttribute("aria-invalid")).toBe("true");
    await blur();
    expect(size.value).toBe("14");
    expect(updates()).toEqual([]);

    await type("1");
    await type("18");
    expect(updates()).toEqual([]);
    await act(async () => { size.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })); });
    expect(updates()).toEqual([["settings_update", { patch: { terminal: { fontSize: 18 } } }]]);
    await blur();
    expect(updates()).toHaveLength(1);
    expect(size.value).toBe("18");
    expect(reset.disabled).toBe(false);

    await act(async () => { reset.click(); });
    expect(mocks.invoke).toHaveBeenLastCalledWith("settings_update", { patch: { terminal: { fontSize: null } } });
    expect(size.value).toBe("14");
    expect(reset.disabled).toBe(true);

    expect(host.querySelector('[role="alert"]')).toBeNull();
    await changed({}, "settings.bad-1.json");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("settings.bad-1.json");
  } finally {
    await act(async () => { root.unmount(); });
  }
});
