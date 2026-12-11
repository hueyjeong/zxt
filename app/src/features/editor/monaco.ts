import { editor, Uri } from "monaco-editor/editor";
import "monaco-editor/features/clipboard/register";
import "monaco-editor/features/find/register";
import "monaco-editor/features/diffEditor/register";
import EditorWorker from "monaco-editor/editor/editor.worker?worker";
import type { Theme } from "../settings/theme";
import type { ApprovedEditorFile } from "./contract";

self.MonacoEnvironment = { getWorker: () => new EditorWorker() };

export const EDITOR_THEME = "zxt";
/** 편집기를 만들기 직전과 테마가 바뀔 때 등록한다. 모듈 로드 시 등록하면 Monaco 서비스가 미리 초기화된다. */
export function defineEditorTheme(theme: Theme) {
  editor.defineTheme(EDITOR_THEME, { base: theme.type === "light" ? "vs" : "vs-dark", inherit: true, rules: [], colors: theme.editor });
  editor.setTheme(EDITOR_THEME);
}

export function createFileModel(file: ApprovedEditorFile) {
  return editor.createModel(file.text, "plaintext", Uri.from({
    scheme: "zxt-editor",
    path: "/file",
    query: file.handle,
  }));
}

export { editor };
