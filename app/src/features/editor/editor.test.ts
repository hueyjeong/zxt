// @vitest-environment jsdom
import { invoke } from "@tauri-apps/api/core";
import { editor, Uri } from "monaco-editor/editor";
import { act, createElement, createRef } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vitest";
import type { ApprovedEditorFile, ConfirmEditorDiscard, EditorFileHandle, EditorReadResult, EditorSaveResult, EditorTransport } from "./contract";
import { connectEditor, type EditorState } from "./editor";
import { EditorTab, type EditorTabActions } from "./EditorTab";
import { localEditorTransport } from "./localEditorIpc";
import { createFileModel } from "./monaco";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => false }));

function file(id: string): ApprovedEditorFile {
  return { handle: id as EditorFileHandle, label: "한글.txt", text: "\uFEFF처음\r\n" };
}

function transport(...files: ApprovedEditorFile[]) {
  const backing = new Map(files.map(({ handle, text }) => [handle, text]));
  const baseline = new Map(backing);
  async function compare(handle: EditorFileHandle): Promise<EditorReadResult> {
    const text = backing.get(handle);
    return text === undefined ? { kind: "denied", message: "unapproved handle" } : { kind: "read", text };
  }
  return {
    backing,
    compare,
    async reload(handle: EditorFileHandle): Promise<EditorReadResult> {
      const result = await compare(handle);
      if (result.kind === "read") baseline.set(handle, result.text);
      return result;
    },
    async save(handle: EditorFileHandle, text: string): Promise<EditorSaveResult> {
      const original = backing.get(handle);
      if (original === undefined) return { kind: "denied", message: "unapproved handle" };
      if (original !== baseline.get(handle)) return { kind: "conflict", current: original };
      backing.set(handle, text);
      baseline.set(handle, text);
      return { kind: "saved" };
    },
  };
}

function open(approved: ApprovedEditorFile, io: EditorTransport) {
  const model = createFileModel(approved);
  const states: EditorState[] = [];
  const session = connectEditor(approved, model, io, (state) => states.push(state));
  return {
    model, session, states,
    get state() { return states[states.length - 1]; },
    text: () => model.getValue(undefined, true),
    close() { session.dispose(); model.dispose(); },
  };
}

describe("파일 편집 버퍼", () => {
  it("동명 파일의 모델과 저장 내용을 핸들별로 격리하고 한글·CRLF·BOM을 보존한다", async () => {
    const left = file("left:/#one");
    const right = file("right:/#one");
    const io = transport(left, right);
    const a = open(left, io);
    const b = open(right, io);
    try {
      expect(a.model.uri.toString()).not.toBe(b.model.uri.toString());
      a.model.applyEdits([{ range: a.model.getFullModelRange(), text: "왼쪽\n" }]);
      b.model.setValue("오른쪽\n");
      await a.session.save();
      expect(io.backing.get(left.handle)).toBe("\uFEFF왼쪽\r\n");
      expect(io.backing.get(right.handle)).toBe(right.text);
      expect(a.state).toMatchObject({ dirty: false, status: { kind: "saved" } });
      expect(b.text()).toBe("오른쪽\n");
      expect(b.state?.dirty).toBe(true);
      await b.session.save();
      expect(io.backing.get(right.handle)).toBe("오른쪽\n");
    } finally {
      a.close();
      b.close();
    }
  });

  it("Monaco가 정규화한 혼합 개행과 BOM을 저장 때 복원한다", async () => {
    const approved = { ...file("mixed-eol"), text: "\uFEFFa\r\nb\nc" };
    const io = transport(approved);
    const tab = open(approved, io);
    try {
      tab.model.applyEdits([{ range: { startLineNumber: 3, startColumn: 1, endLineNumber: 3, endColumn: 2 }, text: "C" }]);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("\uFEFFa\r\nb\nC");
      const removed = { startLineNumber: 1, startColumn: 2, endLineNumber: 2, endColumn: 1 };
      tab.model.pushEditOperations(null, [{ range: removed, text: "" }], () => null);
      tab.model.pushStackElement();
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("\uFEFFab\nC");
      await tab.model.undo();
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("\uFEFFa\r\nb\nC");
      await tab.model.redo();
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("\uFEFFab\nC");
      io.backing.set(approved.handle, "x\ny\r\nz");
      await tab.session.reload(async () => true);
      tab.model.applyEdits([{ range: { startLineNumber: 3, startColumn: 1, endLineNumber: 3, endColumn: 2 }, text: "Z" }]);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("x\ny\r\nZ");
    } finally {
      tab.close();
    }
  });

  it("Monaco가 병합한 1,000개 교체는 원본을 그대로 두고 편집 버퍼를 유지한다", async () => {
    const original = Array.from({ length: 1000 }, (_, i) => `a${i}${i % 2 ? "\n" : "\r\n"}`).join("");
    const approved = { ...file("merged-edits"), text: original };
    const io = transport(approved);
    const save = vi.fn(io.save);
    const tab = open(approved, { ...io, save });
    const events: number[] = [];
    const observer = tab.model.onDidChangeContent((event) => events.push(event.changes.length));
    try {
      tab.model.pushEditOperations(null, Array.from({ length: 1000 }, (_, i) => ({
        range: { startLineNumber: i + 1, startColumn: 1, endLineNumber: i + 1, endColumn: 2 }, text: "B",
      })), () => null);
      tab.model.pushStackElement();
      expect(events).toEqual([1]);
      const edited = original.replace(/a/g, "B").replace(/\r\n|\n/g, tab.model.getEOL());
      await tab.session.save();
      expect(save).not.toHaveBeenCalled();
      expect(io.backing.get(approved.handle)).toBe(original);
      expect(tab.text()).toBe(edited);
      expect(tab.state).toMatchObject({ dirty: true, status: { kind: "failed", message: "원래 줄바꿈을 확인할 수 없어 저장할 수 없습니다" } });
      await tab.model.undo();
      tab.model.applyEdits([{ range: { startLineNumber: 1000, startColumn: 1, endLineNumber: 1000, endColumn: 2 }, text: "C" }]);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe(original.replace("a999", "C999"));
    } finally {
      observer.dispose();
      tab.close();
    }
  });

  it("혼합 개행 밖의 같은 형식 교체는 해당 범위만 바꾼다", async () => {
    const approved = { ...file("bounded-replace"), text: "a\nB\r\nC\nD" };
    const io = transport(approved);
    const tab = open(approved, io);
    try {
      tab.model.applyEdits([{ range: { startLineNumber: 1, startColumn: 1, endLineNumber: 2, endColumn: 2 }, text: "X\nY\nZ" }]);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("X\nY\nZ\r\nC\nD");
      tab.model.applyEdits([{ range: { startLineNumber: 3, startColumn: 1, endLineNumber: 4, endColumn: 2 }, text: "z\nc" }]);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("X\nY\nz\r\nc\nD");
    } finally {
      tab.close();
    }
  });

  it("비교나 다시 읽기가 실패하면 이전 원본을 숨기고 미저장 버퍼와 오류를 유지한다", async () => {
    const approved = file("stale-comparison");
    const io = transport(approved);
    const compare = vi.fn(io.compare);
    const tab = open(approved, { ...io, compare });
    try {
      tab.model.setValue("미저장");
      await tab.session.compare();
      expect(tab.state?.comparison).toBe(approved.text);
      compare.mockResolvedValueOnce({ kind: "failed", message: "missing" });
      await tab.session.compare();
      expect(tab.state).toMatchObject({ dirty: true, comparison: undefined, status: { kind: "failed", message: "missing" } });
      await tab.session.compare();
      compare.mockRejectedValueOnce(new Error("응답 유실"));
      await tab.session.compare();
      expect(tab.state).toMatchObject({ dirty: true, comparison: undefined, status: { kind: "failed", message: "응답 유실" } });
      await tab.session.compare();
      io.backing.delete(approved.handle);
      await tab.session.reload(async () => true);
      expect(tab.state).toMatchObject({ dirty: true, comparison: undefined, status: { kind: "denied", message: "unapproved handle" } });
      expect(tab.text()).toBe("미저장");
    } finally {
      tab.close();
    }
  });

  it("같은 길이의 외부 변경을 비교만 하거나 다시 읽기를 취소하면 원본과 버퍼를 그대로 둔다", async () => {
    const approved = file("conflict");
    const io = transport(approved);
    const tab = open(approved, io);
    try {
      const external = "\uFEFF외부\r\n";
      tab.model.setValue("내 편집\r\n");
      io.backing.set(approved.handle, external);
      await tab.session.save();
      expect(tab.state).toMatchObject({ dirty: true, status: { kind: "conflict" }, comparison: external });
      await tab.session.compare();
      await tab.session.reload(async () => false);
      expect(tab.text()).toBe("내 편집\r\n");
      expect(io.backing.get(approved.handle)).toEqual(external);
      await tab.session.save();
      expect(tab.state?.status.kind).toBe("conflict");
      await tab.session.reload(async () => true);
      expect(tab.text()).toBe(external);
      expect(tab.state?.dirty).toBe(false);
      tab.model.setValue("승인 후 편집\n");
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("승인 후 편집\n");
    } finally {
      tab.close();
    }
  });

  it("편집하지 않은 탭도 다시 읽기 확인을 취소하면 기존 보기를 유지한다", async () => {
    const approved = file("clean-reload");
    const io = transport(approved);
    const tab = open(approved, io);
    try {
      const external = "외부";
      io.backing.set(approved.handle, external);
      await tab.session.reload(async () => false);
      expect(tab.text()).toBe(approved.text);
      expect(tab.state).toMatchObject({ dirty: false, comparison: undefined });
      await tab.session.reload(async () => true);
      expect(tab.text()).toBe(external);
      expect(tab.state?.comparison).toBeUndefined();
    } finally {
      tab.close();
    }
  });


  it("활성 세대와 닫기 이후에는 대기 응답이 보이거나 저장을 시작하지 않는다", async () => {
    const approved = file("stale-response");
    const replies = [Promise.withResolvers<EditorReadResult>(), Promise.withResolvers<EditorReadResult>()];
    const compare = vi.fn<EditorTransport["compare"]>()
      .mockReturnValueOnce(replies[0].promise).mockReturnValueOnce(replies[1].promise);
    const save = vi.fn(transport(approved).save);
    const tab = open(approved, { ...transport(approved), compare, save });
    const close = vi.fn();
    try {
      tab.model.setValue("미저장");
      const first = tab.session.compare();
      expect(tab.session.closeState()).toEqual({ dirty: true, uncertain: false, pending: false });
      tab.session.setActive(false);
      const inactiveState = tab.state;
      await tab.session.save();
      replies[0].resolve({ kind: "read", text: "이전 활성 세대" });
      await first;
      expect(tab.state).toBe(inactiveState);
      tab.session.setActive(true);
      expect(tab.state?.comparison).toBeUndefined();
      const second = tab.session.compare();
      await tab.session.requestClose(async () => true, close);
      expect(close).toHaveBeenCalledWith(approved.handle);
      const closedState = tab.state;
      replies[1].resolve({ kind: "read", text: "닫힌 탭" });
      await second;
      await tab.session.save();
      expect(tab.state).toBe(closedState);
      expect(save).not.toHaveBeenCalled();
    } finally {
      tab.close();
    }
  });

  it("다시 읽기 승인 전의 추가 편집은 요청을 막고, 전송 뒤 탭 전환은 확정 결과를 유지한다", async () => {
    const approved = file("stale-reload");
    const confirmation = Promise.withResolvers<boolean>();
    const reply = Promise.withResolvers<EditorReadResult>();
    const reload = vi.fn(() => reply.promise);
    const tab = open(approved, { ...transport(approved), reload });
    try {
      tab.model.setValue("편집 1");
      const first = tab.session.reload(() => confirmation.promise);
      expect(tab.session.closeState()).toEqual({ dirty: true, uncertain: false, pending: true });
      tab.model.setValue("편집 2");
      confirmation.resolve(true);
      await first;
      expect(tab.session.closeState().pending).toBe(false);
      expect(reload).not.toHaveBeenCalled();
      const second = tab.session.reload(async () => true);
      await vi.waitFor(() => expect(reload).toHaveBeenCalledWith(approved.handle));
      tab.session.setActive(false);
      expect(tab.session.closeState()).toEqual({ dirty: true, uncertain: false, pending: true });
      reply.resolve({ kind: "read", text: "디스크" });
      await second;
      expect(tab.text()).toBe("디스크");
      expect(tab.session.closeState()).toEqual({ dirty: false, uncertain: false, pending: false });
      tab.session.setActive(true);
      expect(tab.state).toMatchObject({ dirty: false, needsReload: false });
    } finally {
      tab.close();
    }
  });

  it("저장 중 추가 입력은 늦은 성공 뒤에도 미저장으로 남긴다", async () => {
    const approved = file("slow-save");
    const io = transport(approved);
    const gate = Promise.withResolvers<void>();
    const tab = open(approved, { ...io, save: async (...args) => { await gate.promise; return io.save(...args); } });
    try {
      tab.model.setValue("저장 대상");
      const saving = tab.session.save();
      tab.model.setValue("다음 편집");
      gate.resolve();
      await saving;
      expect(io.backing.get(approved.handle)).toBe("저장 대상");
      expect(tab.text()).toBe("다음 편집");
      expect(tab.state?.dirty).toBe(true);
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("다음 편집");
      expect(tab.state?.dirty).toBe(false);
    } finally {
      tab.close();
    }
  });

  it("숨은 탭의 저장 결과를 다시 선택할 때 표시하고 다른 버퍼는 유지한다", async () => {
    const first = file("delayed-left");
    const second = file("delayed-right");
    const io = transport(first, second);
    const gate = Promise.withResolvers<void>();
    const a = open(first, { ...io, save: async (...args) => { await gate.promise; return io.save(...args); } });
    const b = open(second, io);
    try {
      b.session.setActive(false);
      a.model.setValue("첫 파일 저장본");
      const saving = a.session.save();
      a.session.setActive(false);
      expect(a.session.closeState()).toEqual({ dirty: true, uncertain: false, pending: true });
      b.session.setActive(true);
      b.model.setValue("둘째 파일 편집본");
      const inactiveState = a.state;
      const otherState = b.state;
      gate.resolve();
      await saving;
      expect(a.session.closeState()).toEqual({ dirty: false, uncertain: false, pending: false });
      expect(a.state).toBe(inactiveState);
      expect(b.state).toBe(otherState);
      expect(io.backing.get(first.handle)).toBe("첫 파일 저장본");
      expect(io.backing.get(second.handle)).toBe(second.text);
      a.session.setActive(true);
      expect(a.state).toMatchObject({ saving: false, dirty: false, status: { kind: "saved" } });
      expect(b.text()).toBe("둘째 파일 편집본");
    } finally {
      a.close();
      b.close();
    }
  });

  it("저장 응답이 오기 전에는 닫기 확정으로 넘어가지 않는다", async () => {
    const approved = file("save-close");
    const io = transport(approved);
    const gate = Promise.withResolvers<void>();
    const tab = open(approved, { ...io, save: async (...args) => { await gate.promise; return io.save(...args); } });
    const confirm = vi.fn(async () => true);
    const close = vi.fn(() => tab.close());
    try {
      tab.model.setValue("저장할 편집본");
      const saving = tab.session.save();
      await tab.session.requestClose(confirm, close);
      expect(tab.state).toMatchObject({ saving: true, busy: "save" });
      expect(close).not.toHaveBeenCalled();
      expect(confirm).not.toHaveBeenCalled();
      expect(io.backing.get(approved.handle)).toBe(approved.text);
      gate.resolve();
      await saving;
      expect(tab.state).toMatchObject({ saving: false, busy: null, dirty: false, status: { kind: "saved" } });
      expect(io.backing.get(approved.handle)).toBe("저장할 편집본");
      await tab.session.requestClose(confirm, close);
      expect(tab.model.isDisposed()).toBe(true);
      expect(confirm).not.toHaveBeenCalled();
    } finally {
      if (!tab.model.isDisposed()) tab.close();
    }
  });

  it.each([
    { current: "디스크 원본", originalExists: true, message: undefined },
    { current: null, originalExists: false, message: undefined },
    { current: undefined, originalExists: undefined, message: "원본 읽기 권한 없음" },
  ])("비교를 닫아도 충돌 원본($current)의 확인 상태와 메시지를 유지한다", async ({ current, originalExists, message }) => {
    const approved = file("dismiss-conflict");
    const io = transport(approved);
    const tab = open(approved, {
      ...io,
      async save() { return { kind: "conflict", current, message }; },
    });
    try {
      tab.model.setValue("미저장 편집본");
      await tab.session.save();
      expect(tab.state?.comparison).toBe(current);
      tab.session.dismissComparison();
      expect(tab.state).toMatchObject({ comparison: undefined, status: { kind: "conflict", originalExists, message }, dirty: true });
      expect(tab.text()).toBe("미저장 편집본");
    } finally {
      tab.close();
    }
  });

  it.each([
    [{ reason: "missing" }, { kind: "conflict", current: null }],
    [{ reason: "modified", diskText: "" }, { kind: "conflict", current: "" }],
    [{ reason: "replaced", diskText: null }, { kind: "conflict", message: "replaced" }],
    [{ reason: "permissionsChanged" }, { kind: "conflict", message: "permissionsChanged" }],
  ])("로컬 충돌 %j의 실제 삭제와 비교 불가를 구분한다", async (conflict, result) => {
    vi.mocked(invoke).mockRejectedValueOnce({ kind: "conflict", conflict });
    const saved = await localEditorTransport.save(file("local-conflict").handle, "미저장");
    expect(saved).toStrictEqual(result);
  });

  it("로컬 저장 결과 미확인 시 복구 경로와 버퍼를 유지하고 다시 읽기 전까지 저장을 막는다", async () => {
    const approved = file("local-publication-unconfirmed");
    const recoveryPath = String.raw`C:\작업 폴더\한글 복구.txt`;
    const ipc = vi.mocked(invoke).mockClear();
    ipc.mockRejectedValueOnce({ kind: "publicationUnconfirmed", recoveryPath });
    const tab = open(approved, localEditorTransport);
    try {
      tab.model.setValue("미저장");
      await tab.session.save();
      expect(tab.state).toMatchObject({
        dirty: true, needsReload: true, status: { kind: "unknown", message: `복구 파일: ${recoveryPath}` },
      });
      await tab.session.save();
      expect(tab.text()).toBe("미저장");
      expect(ipc.mock.calls).toEqual([["editor_local_save", { handle: approved.handle, text: "미저장" }]]);

      ipc.mockResolvedValueOnce("디스크 원본");
      await tab.session.reload(async () => true);
      expect(ipc).toHaveBeenLastCalledWith("editor_local_reload", { handle: approved.handle });
      expect(tab.text()).toBe("디스크 원본");
      expect(tab.state).toMatchObject({ dirty: false, needsReload: false, status: { kind: "ready" } });

      ipc.mockResolvedValueOnce(undefined);
      tab.model.setValue("다시 읽은 뒤 편집");
      await tab.session.save();
      expect(ipc).toHaveBeenLastCalledWith("editor_local_save", { handle: approved.handle, text: "다시 읽은 뒤 편집" });
      expect(tab.state).toMatchObject({ dirty: false, status: { kind: "saved" } });
    } finally {
      tab.close();
    }
  });

  it("읽기 전용 전환은 같은 Monaco 뷰를 유지하며 전송을 막고 대상 탭만 닫는다", async () => {
    const approved = file("shortcut");
    const io = transport(approved);
    const save = vi.fn<EditorTransport["save"]>()
      .mockResolvedValueOnce({ kind: "conflict", message: "원본 읽기 권한 없음" })
      .mockResolvedValueOnce({ kind: "unknown", message: "전송 응답 유실" });
    const compare = vi.fn(io.compare);
    const reload = vi.fn(io.reload);
    const host = document.body.appendChild(document.createElement("div"));
    const actions = createRef<EditorTabActions>();
    const root = createRoot(host);
    const onClose = vi.fn((_handle: EditorFileHandle) => root.render(null));
    const confirmDiscard = vi.fn<ConfirmEditorDiscard>(async () => true);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("CSS", { escape: (value: string) => value.replace(/[^\w-]/g, "\\$&") });
    vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
    const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation(() => ({
      clearRect() {}, fillRect() {}, beginPath() {}, moveTo() {}, lineTo() {}, stroke() {},
    }) as unknown as CanvasRenderingContext2D);
    try {
      const props = {
        ref: actions, file: approved, transport: { save, compare, reload }, confirmDiscard, onClose,
      };
      await act(async () => root.render(createElement(EditorTab, { ...props, active: true })));
      const section = host.querySelector("section")!;
      const status = section.querySelector('output[role="status"]')!;
      const model = editor.getModel(Uri.from({ scheme: "zxt-editor", path: "/file", query: approved.handle }))!;
      const view = editor.getEditors().find((candidate) => candidate.getModel() === model)!;
      expect(view.getOption(editor.EditorOption.readOnly)).toBe(false);
      await act(async () => model.setValue("미저장"));
      const shortcut = () => act(async () => {
        const event = new KeyboardEvent("keydown", { key: "s", ctrlKey: true, bubbles: true, cancelable: true });
        section.querySelector(".monaco-editor")!.dispatchEvent(event);
        expect(event.defaultPrevented).toBe(true);
      });
      await act(async () => root.render(createElement(EditorTab, { ...props, active: true, readOnly: true })));
      expect(view.getOption(editor.EditorOption.readOnly)).toBe(true);
      expect(view.getModel()).toBe(model);
      await shortcut();
      await act(async () => {
        for (const button of section.querySelectorAll("button")) {
          expect(button.disabled).toBe(true);
          button.click();
        }
      });
      expect(save).not.toHaveBeenCalled();
      expect(compare).not.toHaveBeenCalled();
      expect(reload).not.toHaveBeenCalled();
      expect(confirmDiscard).not.toHaveBeenCalled();
      expect(onClose).not.toHaveBeenCalled();
      await act(async () => root.render(createElement(EditorTab, { ...props, active: true })));
      expect(view.getOption(editor.EditorOption.readOnly)).toBe(false);
      expect(view.getModel()).toBe(model);
      expect(section.querySelector("button")?.disabled).toBe(false);
      await shortcut();
      expect(status.textContent).toBe("원본 비교 불가: 원본 읽기 권한 없음");
      await shortcut();
      expect(status.textContent).toBe("저장 결과 미확인: 전송 응답 유실 · 다시 읽기 필요");
      expect(section.querySelector("button")?.disabled).toBe(true);
      await shortcut();
      expect(save.mock.calls).toEqual([[approved.handle, "미저장"], [approved.handle, "미저장"]]);
      await act(async () => root.render(createElement(EditorTab, { ...props, active: false, readOnly: true })));
      expect(section.hidden).toBe(true);
      expect(actions.current?.closeState()).toEqual({ dirty: true, uncertain: true, pending: false });
      expect(model.getValue()).toBe("미저장");
      await act(async () => actions.current?.requestClose());
      expect(confirmDiscard.mock.calls).toEqual([[{ handle: approved.handle, label: approved.label, reason: "close" }]]);
      expect(onClose.mock.calls).toEqual([[approved.handle]]);
      expect(model.isDisposed()).toBe(true);
      expect(save).toHaveBeenCalledTimes(2);
      expect(compare).not.toHaveBeenCalled();
      expect(reload).not.toHaveBeenCalled();
    } finally {
      await act(async () => root.unmount());
      host.remove();
      canvas.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("단절 뒤 늦은 저장 성공은 무시하고 다시 읽어서 실제 원본과 비교한다", async () => {
    const approved = file("disconnect");
    const io = transport(approved);
    const reply = Promise.withResolvers<void>();
    let disconnect: ((message: string) => void) | undefined;
    const tab = open(approved, {
      ...io,
      async save(...args) { await reply.promise; return io.save(...args); },
      subscribeDisconnect(_handle, notify) { disconnect = notify; return () => { disconnect = undefined; }; },
    });
    try {
      disconnect?.("idle");
      expect(tab.state?.status.kind).toBe("disconnected");
      tab.model.setValue("서버가 받은 내용");
      const saving = tab.session.save();
      tab.model.setValue("미저장 편집본");
      disconnect?.("lost final response");
      expect(tab.state).toMatchObject({ saving: true, busy: null, dirty: true, needsReload: true, status: { kind: "unknown" } });
      expect(tab.session.closeState()).toEqual({ dirty: true, uncertain: true, pending: true });
      const close = vi.fn();
      await tab.session.requestClose(async () => true, close);
      expect(close).not.toHaveBeenCalled();
      await tab.session.compare();
      expect(tab.state).toMatchObject({ comparison: approved.text, status: { kind: "compare" }, dirty: true });
      reply.resolve();
      await saving;
      expect(tab.session.closeState()).toEqual({ dirty: true, uncertain: true, pending: false });
      expect(io.backing.get(approved.handle)).toBe("서버가 받은 내용");
      expect(tab.state).toMatchObject({ saving: false, status: { kind: "compare" }, dirty: true, needsReload: true });
      await tab.session.compare();
      expect(tab.state?.comparison).toBe("서버가 받은 내용");
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("서버가 받은 내용");
      expect(tab.text()).toBe("미저장 편집본");
    } finally {
      tab.close();
    }
    expect(disconnect).toBeUndefined();
    expect(editor.getModel(Uri.from({ scheme: "zxt-editor", path: "/file", query: approved.handle }))).toBeNull();
  });

  it("다시 읽기가 단절되면 늦은 읽기 응답은 버퍼나 실제 오류를 바꾸지 못한다", async () => {
    const approved = file("disconnect-reload");
    const reply = Promise.withResolvers<EditorReadResult>();
    const reload = vi.fn(() => reply.promise);
    let disconnect: ((message: string) => void) | undefined;
    const tab = open(approved, {
      ...transport(approved), reload,
      subscribeDisconnect(_handle, notify) { disconnect = notify; return () => { disconnect = undefined; }; },
    });
    try {
      tab.model.setValue("미저장");
      const reading = tab.session.reload(async () => true);
      await vi.waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
      disconnect?.("다시 읽기 중 채널이 끊어졌습니다");
      expect(tab.session.closeState().pending).toBe(true);
      await tab.session.reload(async () => true);
      expect(reload).toHaveBeenCalledTimes(1);
      reply.resolve({ kind: "read", text: "늦은 원본" });
      await reading;
      expect(tab.session.closeState().pending).toBe(false);
      expect(tab.state).toMatchObject({ dirty: true, needsReload: true, busy: null,
        status: { kind: "disconnected", message: "다시 읽기 중 채널이 끊어졌습니다" } });
      expect(tab.text()).toBe("미저장");
    } finally {
      tab.close();
    }
  });

  it("저장 응답 유실 뒤 편집을 되돌려도 폐기 확인이 필요하다", async () => {
    const approved = file("unknown-after-undo");
    const io = transport(approved);
    const save = vi.fn<EditorTransport["save"]>().mockResolvedValue({ kind: "unknown", message: "응답 유실" });
    const tab = open(approved, { ...io, save });
    const confirmation = Promise.withResolvers<boolean>();
    const confirm = vi.fn(() => confirmation.promise);
    const close = vi.fn();
    try {
      tab.model.pushEditOperations(null, [{ range: { startLineNumber: 1, startColumn: 1, endLineNumber: 1, endColumn: 1 }, text: "수정 " }], () => null);
      await tab.session.save();
      await tab.model.undo();
      expect(tab.text()).toBe(approved.text);
      expect(tab.state).toMatchObject({ dirty: true, needsReload: true });
      expect(tab.session.closeState()).toEqual({ dirty: false, uncertain: true, pending: false });
      const closing = tab.session.requestClose(confirm, close);
      expect(tab.session.closeState()).toEqual({ dirty: false, uncertain: true, pending: true });
      confirmation.resolve(false);
      await closing;
      expect(tab.session.closeState()).toEqual({ dirty: false, uncertain: true, pending: false });
      expect(confirm).toHaveBeenCalledWith({ handle: approved.handle, label: approved.label, reason: "close" });
      expect(close).not.toHaveBeenCalled();
    } finally {
      tab.close();
    }
  });

  it("확정 실패, 접근 거부, 단절과 결과 미확인을 구분한다", async () => {
    const approved = file("errors");
    const io = transport(approved);
    const save = vi.fn(io.save);
    const reload = vi.fn(io.reload);
    const tab = open(approved, { ...io, save, reload });
    try {
      tab.model.setValue("미저장");
      for (const kind of ["failed", "denied", "disconnected"] as const) {
        save.mockResolvedValueOnce({ kind, message: "전송 응답" });
        await tab.session.save();
        expect(tab.state).toMatchObject({ dirty: true, needsReload: false, status: { kind, message: "전송 응답" } });
        expect(tab.text()).toBe("미저장");
      }
      save.mockResolvedValueOnce({ kind: "unknown", message: "전송 응답" });
      await tab.session.save();
      expect(tab.state).toMatchObject({ dirty: true, needsReload: true, status: { kind: "unknown", message: "전송 응답" } });
      await tab.session.save();
      await tab.session.reload(async () => false);
      expect(reload).not.toHaveBeenCalled();
      reload.mockResolvedValueOnce({ kind: "denied", message: "읽기 권한 없음" });
      await tab.session.reload(async () => true);
      expect(tab.state).toMatchObject({ dirty: true, needsReload: true, status: { kind: "denied", message: "읽기 권한 없음" } });
      await tab.session.save();
      expect(save).toHaveBeenCalledTimes(4);
      expect(tab.text()).toBe("미저장");

      await tab.session.reload(async () => true);
      expect(tab.text()).toBe(approved.text);
      expect(tab.state).toMatchObject({ dirty: false, needsReload: false, status: { kind: "ready" } });
      tab.model.setValue("다시 읽은 뒤 편집");
      await tab.session.save();
      expect(io.backing.get(approved.handle)).toBe("다시 읽은 뒤 편집");

      tab.model.setValue("응답 유실 뒤에도 보존할 편집");
      save.mockRejectedValueOnce(new Error("응답 유실"));
      await tab.session.save();
      expect(tab.state).toMatchObject({ dirty: true, needsReload: true, status: { kind: "unknown", message: "응답 유실" } });
      await tab.session.save();
      expect(save).toHaveBeenCalledTimes(6);
      expect(tab.text()).toBe("응답 유실 뒤에도 보존할 편집");
    } finally {
      tab.close();
    }
  });

  it("저장, 다른 탭 닫기, 폐기 취소 뒤에는 대상 탭의 닫기 대기를 유지한다", async () => {
    const target = file("wait-target");
    const other = file("wait-other");
    const io = transport(target, other);
    const a = open(target, io);
    const b = open(other, io);
    const waiting = new Set([target.handle, other.handle]);
    const close = (handle: EditorFileHandle) => {
      waiting.delete(handle);
      (handle === target.handle ? a : b).close();
    };
    try {
      a.model.setValue("저장 대상");
      await a.session.save();
      await b.session.requestClose(async () => true, close);
      expect(waiting).toEqual(new Set([target.handle]));
      a.model.setValue("미저장");
      await a.session.requestClose(async () => false, close);
      expect(waiting.has(target.handle)).toBe(true);
      expect(a.text()).toBe("미저장");
      await a.session.requestClose(async () => true, close);
      expect(waiting.size).toBe(0);
      expect(a.model.isDisposed()).toBe(true);
    } finally {
      if (!a.model.isDisposed()) a.close();
      if (!b.model.isDisposed()) b.close();
    }
  });
});
