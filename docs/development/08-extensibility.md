# 확장성 검토

ZXT의 확장 지점은 MCP 서버(도구), 스킬(지침), 테마 파일 세 가지다. 세 가지 모두 `~/.zxt` 아래의 파일로 설치하고, 앱 코드를 불러오지 않는다. VS Code 확장은 색 테마 JSON만 가져온다. `~/.zxt`는 사용자 홈의 `.zxt` 폴더다(`app/src-tauri/src/home.rs`의 `zxt_home`).

| 확장 지점 | 설치 위치 | 다시 읽는 때 | 승인·권한 |
|---|---|---|---|
| MCP 서버 | `~/.zxt/mcp.json` | 에이전트 턴마다, 창 포커스, 설정 화면을 열 때 | 처음 보거나 바뀐 서버 정의는 네이티브 확인 창, 도구 호출은 권한 판정과 카드 |
| 스킬 | `~/.zxt/skills/<이름>/SKILL.md` | 메시지를 보낼 때마다 | 승인 대상이 아니다. 스크립트 실행은 `run_command`의 일반 승인을 거친다 |
| 테마 파일 | `~/.zxt/themes/*.json` | 앱 시작, 창 포커스 | 없음(색 값만 읽는다) |

## MCP 서버

근거: `app/src-tauri/src/ai/mcp/config.rs`, `ai/mcp/client.rs`, `ai/mcp/mod.rs`, `ai/agent/permission.rs`, `app/src-tauri/src/lib.rs`

`~/.zxt/mcp.json`의 `mcpServers`에 서버를 적는다. stdio 서버는 `command`, `args`, `env`, `cwd`를, HTTP 서버는 `"type": "http"`, `url`, `headers`를 쓴다. `"disabled": true`인 서버는 시작하지 않는다.

```json
{
  "mcpServers": {
    "fx": { "command": "node", "args": ["server.js"], "env": { "TOKEN": "${FX_TOKEN}" } },
    "docs": { "type": "http", "url": "https://mcp.example.com/mcp", "headers": { "Authorization": "Bearer ${DOCS_TOKEN}" } }
  }
}
```

- 파일 한도는 1 MiB, 서버는 50개까지다. 파일이 없으면 서버가 없는 것이다.
- 서버 이름은 영문자·숫자·`-`·`_`로 32자까지다. `__`를 넣거나 `_`·`-`로 시작하거나 끝낼 수 없다. 잘못된 항목은 그 서버만 오류다.
- `${VAR}`는 `env`와 `headers`의 값에서만 환경 변수로 바꾼다. `command`, `args`, `url`은 글자 그대로 쓴다. env·헤더 값은 WebView, 로그, 카드에 보이지 않고 이름만 보인다.
- 설정 > MCP의 **가져오기**로 다른 JSON 파일(Claude Code `.mcp.json` 등)의 `mcpServers`를 더할 수 있다. 이름이 같은 서버는 덮어쓰지 않는다.

**적용 시점:** 서버는 첫 에이전트 턴에서 시작한다. 턴마다 설정을 다시 읽어 아직 돌지 않거나 정의가 바뀐 서버를 시작한다. 창으로 돌아올 때와 설정 화면을 열 때도 설정을 다시 읽어, 바뀌거나 꺼지거나 지워진 서버를 끝낸다. 시작은 다음 에이전트 턴에서 한다.

**승인:** 처음 보는 서버 정의는 네이티브 확인 창에서 승인해야 시작한다. 승인한 정의의 해시는 `app_config_dir/mcp-approved.json`에 남고, 정의가 바뀌면 다시 묻는다. 거절한 정의는 정의가 바뀌거나 **다시 시작**을 누르기 전까지 이 실행에서 다시 묻지 않는다.

**권한:** 도구는 `mcp__<서버>__<도구>` 이름으로 모델에 준다. 호출은 실행 모드와 무관하게 `deny` > `ask` > `allow` 규칙 순으로 판정하고, 맞는 규칙이 없으면 카드로 묻는다. 카드의 **항상 허용**은 `~/.zxt/settings.json`의 `permissions.allow`에 `mcp:<서버>__<도구>` 규칙을 남긴다. `*`는 `mcp:<서버>__*`처럼 `__` 뒤의 끝에만 쓴다. 조회 승인 차단 중에는 MCP 도구를 모델에 주지 않는다. 도구 결과는 `<untrusted_tool_result>`로 감싸 모델에 보낸다.

## 스킬

근거: `app/src-tauri/src/ai/skills.rs`, `ai/agent/instructions.rs`, `ai/agent/mod.rs`

스킬 하나는 `~/.zxt/skills/<이름>/` 폴더이고, 그 안에 Agent Skills 규격의 `SKILL.md`가 있다. frontmatter의 `name`은 폴더 이름과 같아야 한다.

```markdown
---
name: log-triage
description: 서비스 로그에서 오류 원인을 찾는 순서
---
1. `journalctl -u <서비스> -n 200`으로 최근 로그를 본다.
```

- 이름은 소문자·숫자·하이픈 1~64자이고, 하이픈으로 시작하거나 끝나거나 연속하지 않는다.
- 이름순으로 100개 폴더까지 읽는다. 심볼릭 링크 폴더는 건너뛴다.
- 설정 > 지침·스킬의 **스킬 폴더 가져오기**로 고른 폴더를 복사할 수 있다. 파일 200개, 10 MiB, 깊이 8을 넘거나 심볼릭 링크가 있으면 복사하지 않고, 같은 이름은 덮어쓰지 않는다.

**적용 시점:** 메시지를 보낼 때마다 다시 읽는다. 오류 없는 스킬의 이름과 설명을 시스템 프롬프트에 8 KiB(컨텍스트 윈도우 16K 미만 모델은 2 KiB)까지 넣는다. 스킬이 하나라도 있으면 모델에 `load_skill`(본문)과 `read_skill_file`(폴더 안 파일) 도구를 준다. 둘 다 32 KiB까지 읽는다. `read_skill_file`은 절대 경로, `..`, 드라이브·스트림 표기, 심볼릭 링크를 거부한다.

**승인·권한:** 스킬 내용은 모델 입력일 뿐이고 승인 정책과 권한 판정에 들어가지 않는다. 스킬이 안내한 스크립트도 `run_command`로 실행하므로 일반 명령과 같은 판정과 카드를 거친다. 대화에는 읽은 스킬 이름과 파일 경로만 보이고 본문은 보이지 않는다.

## 테마 파일

근거: `app/src-tauri/src/settings.rs`의 `themes`, `app/src/features/settings/settings.ts`, `app/src/features/settings/theme.ts`

`~/.zxt/themes/` 아래의 `*.json` 파일 하나가 테마 하나다. 이름순으로 100개까지, 파일마다 1 MiB까지 읽는다. 주석이 있는 JSON(JSONC)도 읽는다. 두 형식을 받는다.

- ZXT 형식: `{ "name", "type", "ui", "terminal", "editor" }`. `type`은 `dark` 또는 `light`다.
- VS Code 색 테마 JSON: `colors`의 값을 화면·터미널·편집기 색으로 옮긴다. `tokenColors`는 읽지 않는다.

```json
{ "name": "Night", "type": "dark", "terminal": { "background": "#101418", "foreground": "#d8dee4" } }
```

빠졌거나 형식이 틀린 색은 같은 종류(다크·라이트)의 내장 테마 값을 쓴다. 테마 ID는 파일 이름이고, 고른 테마는 `~/.zxt/settings.json`의 `theme`에 저장한다. 이름이 겹치면 선택지에서 ` (파일 이름)`을 붙인다. 읽지 못한 파일은 설정 > 모양에 오류로 보인다.

**적용 시점:** 앱을 시작할 때와 창으로 돌아올 때 다시 읽는다. **승인:** 색 값만 읽으므로 승인 절차가 없다.

## VS Code 확장 호스트를 넣지 않는 근거

`monaco-vscode-api`나 Theia로 VS Code 확장 호스트를 넣는 안(D12-B)은 택하지 않았다.

- **워크벤치 전제 API:** 확장 API는 편집기, 뷰, 명령, 언어 서비스를 갖춘 워크벤치 전체를 전제한다. ZXT는 터미널 중심이고 편집기 탭 하나에 Monaco를 쓴다. 확장이 기대하는 면을 다 맞추려면 워크벤치를 들여와야 한다.
- **Marketplace 약관:** Visual Studio Marketplace의 확장은 약관상 Microsoft의 VS Code 제품군에서만 쓸 수 있다. VS Code 밖의 앱은 Marketplace에서 확장을 받아 설치할 수 없다.
- **번들 크기와 유지 비용:** 확장 호스트와 워크벤치 서비스의 크기와 유지 비용이 터미널 앱 본체보다 커진다.

VS Code 쪽에서 가져오는 것은 색 테마 JSON 하나다. 테마 파일을 `~/.zxt/themes/`에 두면 된다.

## UI 플러그인을 다시 검토할 조건

자체 UI 플러그인 API(격리 iframe 또는 WASM, D12-C)는 지금 넣지 않는다. 요구된 사용 사례가 없고, 플러그인에 IPC를 얼마나 열지 통제하는 일이 새 보안 표면이 된다. 다음이 생기면 다시 검토한다.

- MCP 도구, 스킬, 테마 파일로는 만들 수 없는 화면 요구(새 패널, 연결 종류별 화면)가 구체적인 사용 사례로 나온다.
- 그 요구에 필요한 IPC 범위를 명령 목록으로 정할 수 있다. 비밀 값, 연결 자격, 실행 승인을 거치는 명령은 플러그인에 열지 않는다.
- 플러그인의 설치·승인·제거 흐름이 MCP 서버처럼 정의 해시 승인과 네이티브 확인 창으로 설계된다.
