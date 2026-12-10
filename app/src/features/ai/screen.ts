import type { Terminal } from "@xterm/xterm";
import type { editor } from "monaco-editor";

export type ScreenAttachment = { tab: string; kind: string; text: string };
export const refersToScreen = (text: string) => /화면|보이는|터미널|이\s+(?:에러|오류|로그)|\bscreen\b|\bthis\s+error\b/i.test(text);

const sources = new WeakMap<HTMLElement, () => Iterable<string>>();
export function registerScreen(host: HTMLElement, lines: () => Iterable<string>) {
  sources.set(host, lines);
  return () => { sources.delete(host); };
}

export function* terminalLines(term: Terminal) {
  const buffer = term.buffer.active;
  for (let row = 0; row < term.rows; row++) {
    const line = buffer.getLine(buffer.viewportY + row);
    if (!line) break;
    let text = "";
    const cell = buffer.getNullCell();
    for (let col = 0; col < term.cols; col++) {
      if (!line.getCell(col, cell) || !cell.getWidth()) continue;
      text += cell.isInvisible() ? " ".repeat(cell.getWidth()) : cell.getChars() || " ";
    }
    yield text.trimEnd();
  }
}

export function* editorLines(view: editor.ICodeEditor, label: string) {
  const root = view.getDomNode();
  const viewport = root?.querySelector('.editor-scrollable');
  const rows = viewport?.querySelector('.view-lines');
  if (!root || !viewport || !rows) return;
  yield label;
  const bounds = viewport.getBoundingClientRect();
  const range = root.ownerDocument.createRange();
  // 모델에는 렌더링 한도 이후의 원문도 있다. 실제 글리프의 사각형만 판정한다.
  function clipped(node: Text, start: number, end: number): string {
    if (start >= end) return '';
    range.setStart(node, start);
    range.setEnd(node, end);
    const rects = Array.from(range.getClientRects()).filter(r => r.width > 0 && r.height > 0);
    if (!rects.some(r => r.right > bounds.left && r.left < bounds.right && r.bottom > bounds.top && r.top < bounds.bottom)) return '';
    if (rects.every(r => r.left >= bounds.left && r.right <= bounds.right && r.top >= bounds.top && r.bottom <= bounds.bottom)) return node.substringData(start, end - start);
    let mid = Math.floor((start + end) / 2);
    if (node.data.charCodeAt(mid) >= 0xdc00 && node.data.charCodeAt(mid) <= 0xdfff) mid++;
    if (mid <= start || mid >= end) return '';
    return clipped(node, start, mid) + clipped(node, mid, end);
  }
  for (let row = rows.firstElementChild; row; row = row.nextElementSibling) {
    if (!row.classList.contains('view-line')) continue;
    const rect = row.getBoundingClientRect();
    if (rect.bottom <= bounds.top || rect.top >= bounds.bottom) continue;
    const walker = root.ownerDocument.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    let text = '';
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const token = node.parentElement;
      if (!token || !token.checkVisibility({ opacityProperty: true, visibilityProperty: true })) continue;
      text += clipped(node as Text, 0, (node as Text).length);
    }
    yield text.replace(/\u00a0/g, ' ');
  }
}

function* panelLines(panel: HTMLElement) {
  const bounds = panel.getBoundingClientRect();
  const walker = document.createTreeWalker(panel, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, node => {
    if (!(node instanceof Element)) return NodeFilter.FILTER_ACCEPT;
    if (node.matches('input,select,textarea,dialog,script,style,svg,[hidden],[inert],[aria-hidden="true"],[role="listbox"],[contenteditable]')) return NodeFilter.FILTER_REJECT;
    const style = getComputedStyle(node);
    return style.display === "none" || style.visibility !== "visible" || style.opacity === "0" ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_SKIP;
  });
  const range = document.createRange();
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    range.selectNodeContents(node);
    const rect = range.getBoundingClientRect();
    if (rect.width && rect.height && rect.top >= bounds.top && rect.bottom <= bounds.bottom && rect.left >= bounds.left && rect.right <= bounds.right) {
      const parent = node.parentElement!;
      if (parent.contains(document.elementFromPoint(rect.left + 0.1, rect.top + 0.1)) &&
          parent.contains(document.elementFromPoint(rect.right - 0.1, rect.bottom - 0.1))) {
        const text = node.nodeValue!.trim();
        if (text) yield text;
      }
    }
  }
}

/** `hidden`이면 보이지 않는 탭의 터미널 버퍼도 읽는다(메인 모드 대상 탭). */
export function captureScreen(panel: HTMLElement | null, tab: string, kind: string, maxBytes: number, hidden = false): ScreenAttachment | null {
  if (!panel || (!hidden && panel.closest('[hidden],[inert]')) || !Number.isFinite(maxBytes) || maxBytes < 1) return null;
  let lines: Iterable<string>;
  if (kind === 'terminal' || kind === 'editor') {
    const host = panel.querySelector<HTMLElement>(hidden ? '[data-screen-source]' : '[data-screen-source]:not([hidden])');
    const read = host && (hidden || !host.closest('[hidden]')) && sources.get(host);
    if (!read) return null;
    lines = read();
  } else if (kind === 'rdp' || kind === 'vnc') lines = ['그래픽 화면은 텍스트로 읽을 수 없습니다'];
  else lines = panelLines(panel);
  let text = '', rows = 0;
  let bytes = Math.min(65536, Math.floor(maxBytes));
  outer: for (const line of lines) {
    if (rows++) { text += '\n'; bytes--; }
    for (const char of line) {
      const cp = char.codePointAt(0)!;
      const size = cp < 128 ? 1 : cp < 2048 ? 2 : cp < 65536 ? 3 : 4;
      if (size > bytes || (char === '\n' && ++rows > 200)) break outer;
      bytes -= size;
      text += char;
    }
    if (!bytes || rows >= 200) break;
  }
  return { tab, kind, text };
}
