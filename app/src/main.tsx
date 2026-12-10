import React from "react";
import ReactDOM from "react-dom/client";
import "./features/ui/tokens.css";
import App from "./App";
import { loadSettings } from "./features/settings/settings";
import { syncAppTheme } from "./features/settings/theme";
import { TAB_DRAG_TYPE } from "./features/workspace/TabStrip";
import { suppressDefaultContextMenu } from "./features/ui/contextMenu";

// OS 파일 놓기 처리를 껐으므로 앱 밖에서 끌어온 파일·링크가 문서를 이동시키지 않게 막는다.
// 탭 끌기와 입력칸 텍스트 놓기는 그대로 둔다.
for (const type of ["dragover", "drop"] as const) {
  window.addEventListener(type, (event) => {
    const types = event.dataTransfer?.types ?? [];
    // SFTP·원격 데스크톱처럼 파일 놓기를 받은 컴포넌트가 정한 효과는 덮어쓰지 않는다.
    if (event.defaultPrevented || types.includes(TAB_DRAG_TYPE) || !(types.includes("Files") || types.includes("text/uri-list"))) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "none";
  });
}

window.addEventListener("contextmenu", suppressDefaultContextMenu);

// 터미널이 기본 글꼴로 먼저 열렸다가 바뀌지 않도록 설정을 읽은 뒤 그린다.
void loadSettings().then(syncAppTheme).then(() => ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
));
