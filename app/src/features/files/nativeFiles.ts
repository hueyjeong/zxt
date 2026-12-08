import type { DragEvent } from "react";

type HostWebview = { postMessageWithAdditionalObjects?(message: string, objects: FileList): void };
const host = () => (window as unknown as { chrome?: { webview?: HostWebview } }).chrome?.webview;

/** OS에서 끌어온 파일이 들어 있는 끌기인지 확인한다. */
export function hasOsFiles(event: Pick<DragEvent, "dataTransfer">) {
  return !!event.dataTransfer && Array.from(event.dataTransfer.types).includes("Files");
}

/**
 * 놓인 파일의 실제 경로를 백엔드로 넘기고 토큰을 돌려준다. 백엔드 명령은 이 토큰으로 경로를 받는다.
 * 웹뷰가 경로 전달을 지원하지 않거나 파일이 없으면 null이다.
 */
export function sendDroppedFiles(event: Pick<DragEvent, "dataTransfer">): string | null {
  const files = event.dataTransfer?.files;
  const post = host()?.postMessageWithAdditionalObjects;
  if (!files?.length || !post) return null;
  const token = crypto.randomUUID();
  post.call(host(), JSON.stringify({ zxtDrop: token }), files);
  return token;
}
