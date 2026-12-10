// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { captureScreen, editorLines, refersToScreen, registerScreen, terminalLines } from "./screen";

function source(lines: () => Iterable<string>) {
  const panel = document.createElement('section');
  const host = panel.appendChild(document.createElement('div'));
  host.dataset.screenSource = '';
  return { panel, unregister: registerScreen(host, lines) };
}

describe('화면 첨부', () => {
  it('정해진 지시어에만 반응한다', () => {
    for (const term of ['화면', '보이는', '터미널', '이 에러', '이 오류', '이 로그', 'SCREEN', 'This error']) expect(refersToScreen(term)).toBe(true);
    for (const term of ['여기서 설정하는 법 알려 줘', '이거', '위에', 'sunscreen']) expect(refersToScreen(term)).toBe(false);
  });
  it('요청 당시 화면만 읽고 숨기거나 닫으면 읽지 않는다', () => {
    let text = '처음';
    const read = vi.fn(() => [text]);
    const { panel, unregister } = source(read);
    text = '현재';
    expect(captureScreen(panel, '로컬', 'terminal', 1024)).toEqual({ tab: '로컬', kind: 'terminal', text });
    panel.hidden = true;
    expect(captureScreen(panel, '로컬', 'terminal', 1024)).toBeNull();
    panel.hidden = false;
    unregister();
    expect(captureScreen(panel, '로컬', 'terminal', 1024)).toBeNull();
    expect(captureScreen(null, '', 'editor', 1024)).toBeNull();
    expect(read).toHaveBeenCalledTimes(1);
  });
  it('그래픽 화면에는 고정 상태만 첨부한다', () => {
    const { panel } = source(() => { throw new Error('화면 접근'); });
    for (const kind of ['rdp', 'vnc']) expect(captureScreen(panel, '원격', kind, 1024)?.text).toBe('그래픽 화면은 텍스트로 읽을 수 없습니다');
  });
  it('200행에서 읽기를 멈추고 UTF-8 문자를 자르지 않는다', () => {
    const { panel } = source(function* () { for (let i = 0; i < 200; i++) yield '한😀'; throw new Error('초과 행 접근'); });
    expect(captureScreen(panel, '', 'editor', 65536)?.text.split('\n')).toHaveLength(200);
    expect(captureScreen(panel, '', 'editor', 6)?.text).toBe('한');
    expect(captureScreen(panel, '', 'editor', 8)?.text).toBe('한😀\n');
  });
  it('스크롤된 터미널의 실제 행과 열만 읽고 숨김 속성 셀은 제외한다', () => {
    const cell = { index: 0, getWidth: () => 1, getChars: () => String(cell.index), isInvisible: () => cell.index === 1 };
    const getLine = vi.fn(() => ({ getCell: (index: number) => { cell.index = index; return cell; } }));
    const term = { rows: 2, cols: 3, buffer: { active: { viewportY: 15, getLine, getNullCell: () => cell } } };
    expect([...terminalLines(term as unknown as Parameters<typeof terminalLines>[0])]).toEqual(['0 2', '0 2']);
    expect(getLine.mock.calls).toEqual([[15], [16]]);
  });
  it.each([
    { rendered: 'x'.repeat(9998) + '끝!', source: 'x'.repeat(9998) + '끝!비밀', left: 9998, right: 10020, rtl: false, expected: '끝!' },
    { rendered: 'אבגדהו', source: 'אבגדהו', left: 1, right: 4, rtl: true, expected: 'גדה' },
    { rendered: 'אבגדהו', source: 'אבגדהו', left: 0, right: 6, rtl: true, expected: 'אבגדהו' },
  ])('모델 원문 대신 렌더링한 가시 구간만 읽는다: $expected', ({ rendered, source, left, right, rtl, expected }) => {
    const root = document.createElement('div');
    root.innerHTML = '<div class="editor-scrollable"><div class="view-lines"><div class="view-line"><span></span></div></div></div>';
    const viewport = root.firstElementChild!, row = root.querySelector('.view-line')!, token = row.firstElementChild!;
    token.textContent = rendered;
    token.checkVisibility = () => true;
    const box = (x: number, end: number) => ({ left: x, right: end, width: end - x, height: 10, top: 0, bottom: 10 }) as DOMRect;
    viewport.getBoundingClientRect = () => box(left, right);
    row.getBoundingClientRect = () => box(0, rendered.length);
    const range = document.createRange();
    range.getClientRects = () => [rtl ? box(rendered.length - range.endOffset, rendered.length - range.startOffset)
      : box(range.startOffset, range.endOffset)] as unknown as DOMRectList;
    const create = vi.spyOn(document, 'createRange').mockReturnValue(range);
    const view = { getDomNode: () => root, getModel: vi.fn(() => ({ getValue: () => source })) };
    try {
      expect([...editorLines(view as unknown as Parameters<typeof editorLines>[0], '/app/a')]).toEqual(['/app/a', expected]);
      expect(view.getModel).not.toHaveBeenCalled();
    } finally { create.mockRestore(); }
  });
  it('설정 목록·비밀번호·숨겨진 패널은 텍스트 조회 대상에서 제외한다', () => {
    const panel = document.createElement('div');
    panel.innerHTML = '<input type="password" value="비밀"><select><option>연결 이름</option></select><div hidden>숨김</div>';
    expect(captureScreen(panel, '스토리지', 'storage', 1024)?.text).toBe('');
  });
});

describe('메인 모드 대상 탭', () => {
  it('숨은 탭도 세션 화면 소스에서 읽는다', () => {
    const { panel, unregister } = source(() => ['user@host:~$ ']);
    panel.hidden = true;
    expect(captureScreen(panel, '웹', 'terminal', 100)).toBeNull();
    expect(captureScreen(panel, '웹', 'terminal', 100, true)?.text).toBe('user@host:~$ ');
    unregister();
    expect(captureScreen(panel, '웹', 'terminal', 100, true)).toBeNull();
  });
});
