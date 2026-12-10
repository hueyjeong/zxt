import type { IDisposable, Terminal } from "@xterm/xterm";

/** Rust `terminal::ai_run::AiStart`와 같은 모양이다. */
export type AiRunEvent = { id: string; nonce: string; shell: "posix" | "powershell" | "none"; active: boolean };
export type AiRunReport =
  | { kind: "armed"; alternate: boolean }
  | { kind: "exit"; code: number | null; output: string };

const QUIET_MS = 1500;
const LIMIT_MS = 120_000;
const OUTPUT_LINES = 2000;

/** 정규 버퍼의 `from`부터 `to`까지 행을 줄바꿈으로 이어진 논리 줄로 묶는다. */
function lines(term: Terminal, from: number, to: number) {
  const buffer = term.buffer.normal;
  const result: string[] = [];
  for (let row = from; row <= to; row++) {
    const line = buffer.getLine(row);
    if (!line) break;
    const text = line.translateToString(!buffer.getLine(row + 1)?.isWrapped);
    if (line.isWrapped && result.length) result[result.length - 1] += text;
    else result.push(text);
  }
  return result;
}

/** 첫 줄(입력 줄 에코)을 빼고 출력 줄을 돌려준다. */
const output = (rows: string[]) => rows.slice(1).slice(-OUTPUT_LINES).join("\n").trimEnd();

/**
 * 입력 지점에 버퍼 표지를 걸고 `armed`를 보고한 뒤, nonce가 맞는 종료 표지(OSC 7711 또는 `__ZXT<nonce>:<코드>` 출력 줄)를
 * 찾으면 표지 구간의 출력과 종료 코드를 보고한다. 셸 종류 `none`은 출력이 1.5초 멈추면 종료 코드 없이 보고한다.
 */
export function watchAiRun(term: Terminal, start: AiRunEvent, report: (report: AiRunReport) => void): IDisposable {
  const alternate = term.buffer.active.type === "alternate";
  if (alternate) {
    report({ kind: "armed", alternate });
    return { dispose() {} };
  }
  const marker = term.registerMarker(0);
  const from = () => Math.max(marker.line, 0);
  const cursor = () => term.buffer.normal.baseY + term.buffer.normal.cursorY;
  const text = new RegExp(`__ZXT${start.nonce}:(-?\\d+)`);
  let quiet: ReturnType<typeof setTimeout> | undefined;
  // 이미 표지가 없다고 확인한 논리 줄 뒤의 첫 줄이다. 스크롤백이 잘려도 같은 줄을 가리키도록 표지로 둔다.
  let checked: ReturnType<Terminal["registerMarker"]> | undefined;
  let done = false;
  const finish = (code: number | null, rows: string[]) => {
    if (done) return;
    done = true;
    run.dispose();
    report({ kind: "exit", code, output: output(rows) });
  };
  const osc = term.parser.registerOscHandler(7711, (data) => {
    const [nonce, code] = data.split(";");
    if (nonce === start.nonce && start.shell !== "none") finish(Number.parseInt(code, 10), lines(term, from(), cursor()));
    return true;
  });
  const parsed = term.onWriteParsed(() => {
    if (start.shell === "none") {
      clearTimeout(quiet);
      quiet = setTimeout(() => finish(null, lines(term, from(), cursor())), QUIET_MS);
      return;
    }
    if (term.buffer.active.type === "alternate") return;
    const end = cursor();
    if (!lines(term, Math.max(from(), checked?.line ?? 0), end).some((row) => text.test(row))) {
      let last = end;
      while (last > from() && term.buffer.normal.getLine(last)?.isWrapped) last--;
      checked?.dispose();
      checked = term.registerMarker(last - end);
      return;
    }
    const rows = lines(term, from(), end);
    const index = rows.findIndex((row) => text.test(row));
    const match = text.exec(rows[index])!;
    finish(Number.parseInt(match[1], 10), [...rows.slice(0, index), rows[index].slice(0, match.index)]);
  });
  const limit = setTimeout(() => run.dispose(), LIMIT_MS);
  const run = {
    dispose() {
      done = true;
      clearTimeout(quiet);
      clearTimeout(limit);
      osc.dispose();
      parsed.dispose();
      marker.dispose();
      checked?.dispose();
    },
  };
  report({ kind: "armed", alternate });
  return run;
}
