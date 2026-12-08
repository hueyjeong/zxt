import { useImperativeHandle, useLayoutEffect, useRef, useState, type DragEvent, type Ref } from "react";
import { ArrowUp, ClipboardPaste, Copy, FilePen, FolderOpen, House, RefreshCw, Trash2 } from "lucide-react";
import type { ApprovedEditorFile, EditorTransport } from "../editor/contract";
import { FileBrowser, sameEntry, type EntryRef, type FileEntry } from "../files/FileBrowser";
import { hasOsFiles, sendDroppedFiles } from "../files/nativeFiles";
import { IconButton } from "../ui/controls";
import { sftpError, sftpSession, type SftpListing, type SftpSession, type UploadSource } from "./sftpIpc";
import "./sftp.css";

export interface SftpPanelActions {
  confirmClose(): Promise<void>;
}

type Props = {
  readonly sshSessionId: string;
  readonly closing?: boolean;
  readonly closeRef?: Ref<SftpPanelActions>;
  readonly onEditFile: (file: ApprovedEditorFile, transport: EditorTransport, close: () => Promise<void>) => void;
};

type Crumb = Readonly<{ id: string; name: string }>;
type Pending = "opening" | "listing" | "editing" | "uploading" | "copying" | "moving" | "deleting";
type Conflict = Readonly<{ entryId: string | null; source: UploadSource; names: readonly string[] }>;
const pendingText: Record<Pending, string> = {
  opening: "SFTP 연결 중", listing: "폴더 불러오는 중", editing: "파일 여는 중", uploading: "업로드 중", copying: "복사 준비 중",
  moving: "이동 중", deleting: "삭제 중",
};

type Attempt = {
  io: SftpSession;
  started: boolean;
  stopped: boolean;
  busy: boolean;
  opened: Promise<SftpListing | undefined>;
  release?: Promise<void>;
};

function stop(attempt: Attempt) {
  attempt.stopped = true;
  return attempt.release ??= attempt.opened.catch(() => undefined).then(async () => {
    if (attempt.started) await attempt.io.detach();
  }).catch((error: unknown) => {
    attempt.release = undefined;
    throw error;
  });
}

export function SftpPanel(props: Props) {
  return <SftpSessionPanel key={props.sshSessionId} {...props} />;
}

function SftpSessionPanel({ sshSessionId, closing, closeRef, onEditFile }: Props) {
  const attempt = useRef<Attempt | null>(null);
  const editListener = useRef(onEditFile);
  useLayoutEffect(() => { editListener.current = onEditFile; }, [onEditFile]);
  const [directory, setDirectory] = useState<{ listing: SftpListing; path: readonly Crumb[] }>();
  const [selected, setSelected] = useState<EntryRef | null>(null);
  const [pending, setPending] = useState<Pending | null>("opening");
  const [closed, setClosed] = useState(false);
  const [error, setError] = useState("");
  const [conflict, setConflict] = useState<Conflict | null>(null);
  const [dropping, setDropping] = useState(false);
  const [removing, setRemoving] = useState<FileEntry | null>(null);

  useLayoutEffect(() => {
    const io = sftpSession(sshSessionId);
    const current: Attempt = {
      io, started: false, stopped: false, busy: false,
      opened: Promise.resolve().then(() => {
        // StrictMode에서 즉시 해제된 첫 마운트는 연결을 열지 않는다.
        if (current.stopped) return;
        current.started = true;
        return io.attach();
      }),
    };
    attempt.current = current;
    void current.opened.then((listing) => {
      if (!current.stopped && listing) setDirectory({ listing, path: [] });
    }, (error: unknown) => {
      if (!current.stopped) setError(`SFTP 연결 실패: ${sftpError(error).message}`);
    }).finally(() => {
      if (!current.stopped) setPending(null);
    });
    return () => {
      attempt.current = null;
      void stop(current).catch(() => { /* SSH 종료 시 백엔드가 세션을 정리한다. */ });
    };
  }, [sshSessionId]);

  useImperativeHandle(closeRef, () => ({
    async confirmClose() {
      const current = attempt.current;
      if (!current) return;
      setClosed(true);
      try {
        await stop(current);
      } catch (error) {
        throw new Error(sftpError(error).message);
      }
    },
  }), []);

  async function navigate(entryId: string | null, path: readonly Crumb[]) {
    const current = attempt.current;
    if (!current || current.stopped || current.busy || closing) return;
    current.busy = true;
    setPending("listing");
    setError("");
    try {
      const listing = await current.io.list(entryId);
      if (current.stopped) return;
      // 목록마다 항목 ID가 새로 발급되므로 이전 선택은 유지하지 않는다.
      setDirectory({ listing, path });
      setSelected(null);
    } catch (error) {
      if (!current.stopped) setError(`폴더 열기 실패: ${sftpError(error).message}`);
    } finally {
      current.busy = false;
      if (!current.stopped) setPending(null);
    }
  }

  async function edit(entryId: string) {
    const current = attempt.current;
    if (!current || current.stopped || current.busy || closing) return;
    current.busy = true;
    setPending("editing");
    setError("");
    try {
      const file = await current.io.open(entryId);
      if (!current.stopped) editListener.current(file, current.io.transport, () => current.io.close(file.handle));
    } catch (error) {
      if (!current.stopped) setError(`파일 열기 실패: ${sftpError(error).message}`);
    } finally {
      current.busy = false;
      if (!current.stopped) setPending(null);
    }
  }

  /** 작업 하나만 실행한다. 끝나면 true를 돌려 목록 갱신 여부를 알린다. */
  async function task(kind: Pending, failure: string, run: (io: SftpSession) => Promise<boolean>) {
    const current = attempt.current;
    if (!current || current.stopped || current.busy || closing) return false;
    current.busy = true;
    setPending(kind);
    setError("");
    try {
      return await run(current.io) && !current.stopped;
    } catch (error) {
      if (!current.stopped) setError(`${failure}: ${sftpError(error).message}`);
      return false;
    } finally {
      current.busy = false;
      if (!current.stopped) setPending(null);
    }
  }

  async function upload(entryId: string | null, source: UploadSource, overwrite = false) {
    setConflict(null);
    const done = await task("uploading", "업로드 실패", async io => {
      const result = await io.upload(entryId, source, overwrite);
      if (result.status === "done") return true;
      if (!attempt.current?.stopped) setConflict({ entryId, source, names: result.names });
      return false;
    });
    if (done) await navigate(here, path);
  }

  function copy(entryId: string) {
    void task("copying", "복사 실패", async io => { await io.copy([entryId]); return false; });
  }

  async function move(entryId: string, target: string | null) {
    if (await task("moving", "이동 실패", async io => { await io.move([entryId], target); return true; })) await navigate(here, path);
  }

  async function remove(entry: FileEntry) {
    setRemoving(null);
    if (await task("deleting", "삭제 실패", async io => { await io.remove([entry.key]); return true; })) await navigate(here, path);
  }

  /** 창 안에서 놓인 위치의 폴더 행이나 경로 버튼으로 옮긴다. */
  function dropInside(entry: FileEntry, [x, y]: readonly [number, number]) {
    const target = document.elementFromPoint(x / devicePixelRatio, y / devicePixelRatio);
    const crumb = target?.closest<HTMLElement>("[data-move-target]");
    if (crumb) {
      void move(entry.key, crumb.dataset.moveTarget || null);
      return;
    }
    const row = target?.closest<HTMLElement>('[data-kind="folder"]');
    const folder = row && directory?.listing.entries.find(item => item.kind === "folder" && item.name === row.title);
    if (folder && folder.key !== entry.key) void move(entry.key, folder.key);
  }

  function dragStart(entry: FileEntry, event: DragEvent<HTMLElement>) {
    // 웹 끌기 대신 마우스 버튼이 눌린 동안 OS 끌기를 시작한다.
    event.preventDefault();
    const current = attempt.current;
    if (!current || current.stopped || current.busy || closing) return;
    setError("");
    current.io.drag([entry.key]).then(point => {
      if (point && !current.stopped) dropInside(entry, point);
    }, (error: unknown) => {
      if (!current.stopped) setError(`끌어놓기 실패: ${sftpError(error).message}`);
    });
  }

  function drop(event: DragEvent<HTMLElement>) {
    setDropping(false);
    if (!directory || !hasOsFiles(event)) return;
    event.preventDefault();
    const row = (event.target as Element).closest<HTMLElement>('[data-kind="folder"]');
    const folder = row && directory.listing.entries.find(entry => entry.kind === "folder" && entry.name === row.title);
    const token = sendDroppedFiles(event);
    if (token) void upload(folder ? folder.key : here, { kind: "drop", token });
    else setError(`업로드 실패: ${sftpError({ kind: "dropMissing" }).message}`);
  }

  function open(entry: FileEntry) {
    if (!directory) return;
    if (entry.kind === "file") {
      void edit(entry.key);
      return;
    }
    const folder = directory.listing.entries.find(item => item.kind === "folder" && item.key === entry.key);
    if (folder) void navigate(folder.key, [...directory.path, { id: folder.key, name: folder.name }]);
  }

  const busy = pending !== null;
  const path = directory?.path ?? [];
  const here = path[path.length - 1]?.id ?? null;
  const current = selected && directory?.listing.entries.some(entry => sameEntry(entry, selected)) ? selected : null;
  return <section className="sftp-panel" aria-label="SFTP">
    <header className="sftp-bar">
      <nav className="sftp-path" aria-label="SFTP 경로" ref={node => { if (node) node.scrollLeft = node.scrollWidth; }}>
        <button type="button" className="sftp-crumb home" title="시작 폴더" aria-label="시작 폴더" data-move-target=""
          aria-current={directory && !path.length ? "location" : undefined} disabled={busy || !directory || !path.length}
          onClick={() => void navigate(null, [])}><House aria-hidden="true" /></button>
        {path.map((crumb, index) => <span key={crumb.id} className="sftp-crumb-item">
          <span className="sftp-crumb-sep" aria-hidden="true">/</span>
          <button type="button" className="sftp-crumb" title={crumb.name} data-move-target={crumb.id} aria-current={index === path.length - 1 ? "location" : undefined}
            disabled={busy || index === path.length - 1} onClick={() => void navigate(crumb.id, path.slice(0, index + 1))}>{crumb.name}</button>
        </span>)}
      </nav>
      <div className="sftp-actions">
        <IconButton small icon={ArrowUp} label="상위 폴더" disabled={busy || !directory || !path.length}
          data-move-target={path.length ? path[path.length - 2]?.id ?? "" : undefined}
          onClick={() => directory && void navigate(directory.listing.parentEntryId, path.slice(0, -1))} />
        <IconButton small icon={RefreshCw} label="새로고침" className={pending === "listing" ? "spinning" : undefined} disabled={busy || !directory}
          onClick={() => void navigate(path[path.length - 1]?.id ?? null, path)} />
      </div>
    </header>
    {error && !closed && <p role="alert" className="sftp-line error">{error}</p>}
    {!closed && pending && <p role="status" className="sftp-line">{pendingText[pending]}</p>}
    {conflict && !closed && <div role="alertdialog" aria-label="덮어쓰기 확인" className="sftp-line sftp-confirm">
      <span className="sftp-confirm-names">{conflict.names.join(", ")}</span>
      <button type="button" className="ui-button" disabled={busy} onClick={() => void upload(conflict.entryId, conflict.source, true)}>덮어쓰기</button>
      <button type="button" className="ui-button ghost" autoFocus onClick={() => setConflict(null)}>취소</button>
    </div>}
    {removing && !closed && <div role="alertdialog" aria-label="삭제 확인" className="sftp-line sftp-confirm">
      <span className="sftp-confirm-names">{removing.name}</span>
      <button type="button" className="ui-button danger" disabled={busy} onClick={() => void remove(removing)}>삭제</button>
      <button type="button" className="ui-button ghost" autoFocus onClick={() => setRemoving(null)}>취소</button>
    </div>}
    {directory && <div className="sftp-files" inert={closing || closed} aria-busy={busy && !closed} data-drop={dropping ? "" : undefined}
      onDragOver={event => {
        if (busy || !hasOsFiles(event)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "copy";
        setDropping(true);
      }}
      onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropping(false); }}
      onDrop={drop}
      onKeyDown={event => {
        if (event.key === "Delete" && current && !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey) {
          event.preventDefault();
          setRemoving(directory.listing.entries.find(entry => sameEntry(entry, current)) ?? null);
          return;
        }
        if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
        const key = event.key.toLowerCase();
        if (key === "c" && current) copy(current.key);
        else if (key === "v") void upload(here, { kind: "clipboard" });
        else return;
        event.preventDefault();
      }}>
      <FileBrowser compact label="SFTP 파일 목록" entries={directory.listing.entries} selected={current} busy={busy}
        onSelect={entry => setSelected({ kind: entry.kind, key: entry.key })} onOpen={open} onDragStart={dragStart}
        onParent={path.length ? () => void navigate(directory.listing.parentEntryId, path.slice(0, -1)) : undefined}
        menuItems={entry => [
          entry.kind === "folder"
            ? { label: "열기", icon: FolderOpen, disabled: busy, onSelect: () => open(entry) }
            : { label: "편집", icon: FilePen, disabled: busy, onSelect: () => open(entry) },
          { label: "복사", icon: Copy, disabled: busy, onSelect: () => copy(entry.key) },
          { label: "붙여넣기", icon: ClipboardPaste, disabled: busy,
            onSelect: () => void upload(entry.kind === "folder" ? entry.key : here, { kind: "clipboard" }) },
          { label: "삭제", icon: Trash2, disabled: busy, onSelect: () => setRemoving(entry) },
        ]} empty="빈 폴더" />
    </div>}
  </section>;
}
