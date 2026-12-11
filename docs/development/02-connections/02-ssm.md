# C02 회사 SSO로 관리 노드를 찾아 메인 셸 열기

선행: C01

**사용자 결과:** 프로필·리전·관리 노드를 고르면 SSH 키 없이 메인 탭이 열린다. 같은 노드에 탭을 두 개 열어도 입력과 종료는 탭별로 독립한다.

**준비물:** 네이티브 Windows 11(한국어 두벌식)·Ubuntu 24.04 GNOME Wayland(IBus Hangul 두벌식), 두 PC의 AWS CLI v2와 공식 Session Manager 플러그인, IAM Identity Center 시험 프로필, UTF-8 대화형 셸이 있는 승인된 비운영 온라인 노드. 관리자에게 목록 조회·세션 시작·자기 세션 종료와 검증용 세션 상태 조회 범위를 확인한다. 빈 리전, 조회가 거부된 시험 프로필, 만료된 별도 시험 로그인, 오프라인 시험 노드를 준비한다. 설치·권한 변경·Agent 정지는 앱 밖에서 별도 승인받는다.

Linux에서는 관리자가 [AWS CLI v2 공식 안내의 시스템 설치(`--system`)](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html#install-linux)와 [Session Manager 플러그인 공식 Linux 설치 안내](https://docs.aws.amazon.com/systems-manager/latest/userguide/install-plugin-linux-overview.html)에 따라 두 도구를 설치해야 한다. C02는 root가 소유하고 일반 사용자가 수정할 수 없는 시스템 설치만 지원한다. 사용자 홈 설치는 미지원이다.

AWS의 [Session Manager 플러그인 릴리스 기록](https://docs.aws.amazon.com/systems-manager/latest/userguide/plugin-version-history.html)에 명시된 지원 하한은 `1.2.764.0`이다. C02는 Windows에서 국제 키보드 수정이 포함된 `1.2.792.0`부터 지원한다. 설치된 버전이 하한보다 낮으면 필요한 버전과 업그레이드 오류를 표시한다.

| Given (조건) | When (행동) | Then (관찰) |
|---|---|---|
| 선택한 프로필·리전에 온라인 노드가 있다 | 세션 편집 창에서 시험·저장 후 같은 노드를 두 번 연다 | 독립된 두 탭에서 `whoami`가 응답한다. 첫 탭을 닫은 뒤에도 둘째 탭은 입력을 받고 첫 AWS 세션만 끝난다. |
| 시험 로그인이 만료됐다 | 목록을 요청하고 재로그인을 선택한다 | 만료 상태와 해당 프로필이 보인다. 사용자가 브라우저 인증을 끝내면 같은 프로필·리전으로 다시 조회한다. |
| 조회 성공 0건 / IAM 거부 / 노드 연결 끊김 / 플러그인 누락 | 각각 조회 또는 열기를 시도한다 | 빈 목록 / 권한 거부 / 노드 연결 불가 / 로컬 플러그인 없음으로 구분한다. 실패한 연결의 입력과 선택은 남는다. |

## 개발 순서

1. **Red — 실패 위치부터 구별한다.** `app/src/features/ssm/ssm.test.ts`에 프로필 전환 중 예전 조회 응답, 빈 목록과 조회 오류, 탭별 종료 이벤트를 넣는다. `app/src-tauri/src/ssm/`의 Rust 시험은 CLI 종료 코드·서비스 오류 코드·목록 JSON을 입력으로 삼는다. `AccessDeniedException`, `TargetNotConnected`, 만료, 실행 파일 누락, 분류할 수 없는 실패를 서로 다른 결과로 기대한다. 미분류 오류를 만료나 0건으로 바꾸면 실패다.
2. **Green — 편집 창의 선택을 실제 계정에 연결한다.** Rust에서 `aws configure list-profiles`로 후보를 읽고, 선택한 프로필의 `aws configure get region --profile <profile>` 값을 리전 선택의 초깃값으로 쓴다. 리전이 없으면 사용자가 승인된 리전을 지정한다. `aws ssm describe-instance-information --profile <profile> --region <region> --output json --no-cli-pager`의 자동 페이지 처리를 유지하고 `InstanceInformationList`의 `InstanceId`, `PingStatus`, `ComputerName`, `IPAddress`, `PlatformName`, `Name`을 읽는다. `Online`만 시작 가능하다. 노드 이름은 같은 자격으로 `aws ec2 describe-instances --region <region> --filters Name=instance-id,Values=<id,…>`(100개씩, 10초 한도)를 불러 얻은 `Name` 태그다. 필터 조회라 종료돼 없어진 ID가 섞여도 나머지 태그는 받는다. 이 호출이 실패하면(`ec2:DescribeInstances` 권한 없음, 시간 초과 등) 오류 분류만 표준 오류에 한 줄 남기고 `ComputerName`을 쓴다. 하이브리드 활성화(`mi-`) 노드는 SSM의 `Name`을 쓴다. 선택 화면은 검색 입력과 이름순 목록(이름, ID, IP, 플랫폼)을 보여 주고, 검색 점수는 빠른 열기와 같다. 노드를 고르면 비어 있는 연결 이름 칸을 노드 이름으로 채운다. 연결 트리 행의 `title`은 인스턴스 ID다. 표시명은 노드 ID를 대신할 수 없다. 모든 AWS 작업에 같은 프로필·리전을 명시하고 자격 증명·토큰 파일의 처리는 CLI에 맡긴다. 명령은 셸 문자열 대신 실행 파일과 인자 배열로 만든다.
3. **Green — 복구 동작을 오류에 맞춘다.** SSO 만료일 때만 로컬 UI의 재로그인 동작으로 `aws sso login --profile <profile>`을 시작한다. 완료 뒤 목록을 다시 조회한다. IAM 거부에 로그인 반복, 빈 목록에 자동 리전 전환은 하지 않는다. `session-manager-plugin --version`의 실행 파일 부재를 서비스 실패와 구별한다. 프로필·리전 변경이나 편집 창 취소는 기존 조회의 결과를 폐기한다.
4. **Green — 같은 터미널 경로를 연다.** `app/src-tauri/src/ssm/`에서 공식 `aws ssm start-session --profile <profile> --region <region> --target <instance-id>`를 기존 PTY로 시작한다. C01의 연결 시험도 실제 세션을 열어 응답을 확인하고 시험 소유 세션을 닫은 뒤 결과를 돌려준다. 실제 탭은 Rust 발급 앱 세션 ID별로 PTY·자식 핸들과 프로필·리전·노드를 소유한다. AWS 세션 ID와 앱 ID는 다른 값이다. 소유권을 확인할 수 있도록 시작 시 `--reason`에 앱이 만든 요청별 난수를 넣고 `DescribeSessions`의 Reason·Owner·Target과 대조해 정확히 일치한 AWS 세션 ID만 취급한다. 원격 화면 텍스트는 소유권 근거가 아니다. 탭 닫기·취소 시 그 세션만 정상 종료하고 자식과 플러그인을 회수한다. 강제 단절 뒤 종료가 불분명하면 소유권이 확인된 ID만 `terminate-session` 대상으로 삼고 상태를 재조회한다. 조회나 종료 권한이 없으면 `종료 확인 불가`와 대상만 남긴다. 같은 노드 전체 또는 프로세스 이름으로 정리하지 않는다.
5. **자동 검증 후 T3를 시연한다.** 모든 명령은 후속 구현 시 실행한다. `app/`에서 `npx vitest run src/features/ssm/ssm.test.ts`, `cargo test --manifest-path src-tauri/Cargo.toml ssm`의 실제 시험 건수를 기록하고 `npm run tauri dev`로 앱을 연다. 각 OS의 일반 터미널에서 4단계 기준선 명령의 꺾쇠 값을 시험 값으로 치환해 `whoami` 결과를 확인하고 `exit`한다. 앱 편집 창과 두 탭에서 같은 노드로 반복한다. 한 탭을 닫은 뒤 `aws ssm describe-sessions --state History --filters key=SessionId,value=<종료한-AWS-ID> --profile <profile> --region <region>`의 `Terminated`와 남은 탭의 새 `whoami` 응답을 대조한다. 실패 조건은 각각 준비한 시험 환경에서 재현하며 다른 사용자의 캐시·권한·Agent를 바꾸지 않는다.
6. **T1 원격을 별도로 판정한다.** 각 OS의 실제 SSM 탭에서 앞에 `A`를 입력한 뒤 물리 두벌식 키로 `ㅎ → ㅏ → ㄴ → Backspace`를 눌러 `한 → 하`를 본다. `ㄴ`과 공백으로 확정해 `A한 `이 되고, Backspace 두 번으로 `A`만 남아야 한다. 입력은 제출하지 말고 취소한다. 앱 내부 합성 이벤트나 로컬 PTY 결과로 대체하지 않는다.

### 검색 IPC 통합

Tauri 빌더는 `ssm::ipc::lifecycle()`을 플러그인으로 등록한다. 앱 호출 처리기는 `ssm::ipc::COMMAND`를 받으면 `ssm::ipc::dispatch(invoke)`를 동기적으로 호출하고 `true`를 반환한다. 빌드의 `AppManifest`는 `ssm_discovery`를 등록하며, `allow-ssm-discovery`는 로컬 `main` 웹뷰에만 부여한다. 수명 플러그인에는 별도 호출 명령이 없다.

JS는 문서에서 `window.__ZXT_SSM_DOCUMENT__`를 읽는다. 아직 값이 없으면 `zxt:ssm-document`를 기다린 뒤 읽고, 대기 중 취소되면 호출하지 않는다. 호출 형식은 `invoke("ssm_discovery", { document, request })`이며, 하나의 작업에는 시작 시 읽은 문서 값을 끝까지 사용한다.

| `request` | 성공 값 |
|---|---|
| `{ action: "reserve" }` | 문자열 `requestId` |
| `{ action: "run", requestId, operation: { kind: "listProfiles" } }` | `{ name: string, kind: "sso" \| "login" }[]` |
| `{ action: "run", requestId, operation: { kind: "firstLogin", region } }` | `null` |
| `{ action: "run", requestId, operation: { kind: "installGuide", guide: "awsCli" \| "plugin" } }` | `null` |
| `{ action: "run", requestId, operation: { kind: "configuredRegion", profile } }` | `string \| null` |
| `{ action: "run", requestId, operation: { kind: "listOnlineNodes", profile, region } }` | `{ caller: { account: string, arn: string }, nodes: { instanceId: string, name?: string, ip?: string, platform?: string }[] }` |
| `{ action: "relogin", requestId }` | `null` |
| `{ action: "cancel", requestId }` | `null` |

명령 실패는 `{ code }`로 거부된다. `code`는 `ssm::ipc::Code`의 값이며(`PluginMissing`, `AwsCliUpgradeRequired`, `CallerChanged` 포함) 프런트는 목록에 없는 값만 `Unknown`으로 바꾼다. 선택 화면은 코드마다 문구와 단추 하나를 둔다: `SsoLoginRequired`·`CredentialsExpired`는 **다시 로그인**, `AwsCliMissing`·`AwsCliNotV2`·`AwsCliUpgradeRequired`·`PluginMissing`은 **설치 안내 열기**, `InvalidRegion`은 **리전 입력**(리전 칸으로 포커스), `CallerChanged`·`InteractiveRequired`는 **프로필 다시 선택**(프로필 칸으로 포커스), 그 밖은 **다시 시도**. `SsoLoginRequired` 또는 `CredentialsExpired`를 반환한 노드 조회만 해당 ID로 한 번 재로그인할 수 있다.

프로필 목록은 종류(SSO, `aws login`, 액세스 키, `credential_process`, 역할)를 함께 보여 준다. 노드 목록 아래에는 노드를 조회한 STS 호출자의 계정 번호와 ARN(`caller`)을 노드 수와 관계없이 표시한다. 지원하는 프로필이 하나도 없으면 리전 칸과 **AWS 로그인** 단추가 나온다. `firstLogin`은 AWS CLI 2.32.0 이상에서 `aws login --profile default --region <region>`을 사용자 설정 파일(프로필 목록을 읽은 `AWS_CONFIG_FILE` 또는 `~/.aws/config`)과 사용자 로그인 캐시로 실행한다. 리전을 넘겨 새 프로필의 대화형 리전 질문을 막는다. 설정이나 자격 파일에 프로필이 하나라도 있으면 종류와 무관하게 실행하지 않고 `UnsupportedProfile`로 끝난다. 로그인 중에는 **취소** 단추로 요청을 취소한다. 로그인 뒤 목록 읽기가 실패하면 **다시 시도**로 다시 읽을 때 `default`를 고른다. 성공하면 목록을 다시 읽고 `default`를 골라 노드 목록까지 조회한다.

`installGuide`는 Rust에 고정된 AWS 공식 설치 문서(AWS CLI는 설치 안내, 플러그인은 OS별 안내)만 OS 기본 브라우저로 연다(Windows는 `GetWindowsDirectoryW` 아래 `explorer.exe`, macOS `/usr/bin/open`, Linux `/usr/bin/xdg-open`). 여는 프로그램을 시작만 하고 끝나기를 기다리지 않는다. 시작하지 못하면 단추 옆에 `설치 안내 열기 실패: <오류>`를 표시한다. WebView는 종류 값만 보내며 URL을 넘길 수 없다. AWS CLI가 없어도 열리도록 CLI 확인 전에 처리한다. 사용자가 재로그인을 고르면 같은 ID를 보내고, 성공하면 새 ID로 같은 프로필·리전을 조회한다. 취소가 ID 발급보다 먼저 오면 발급 직후 `cancel`만 호출한다. 프로필·리전 전환 또는 편집 창 닫기에서는 대기 중인 요청과 미사용 만료 ID를 `cancel`로 정리한다. 문서 전환·창 종료에서는 Rust가 해당 문서의 요청을 취소한다.

격리 시험: `cargo test --manifest-path app/src-tauri/Cargo.toml ssm::ipc::tests`.

### 저장 대상의 AWS 재로그인

SSM 셸, SSH-over-SSM, SSM 경로의 RDP·VNC, SSM 포트 전달을 열다가 `SSM: AWS 재로그인 필요`로 실패하면 해당 위치에 `AWS 로그인` 단추(`LogIn`)를 표시한다. SSO 프로필과 `aws login` 프로필이 같은 단추를 쓴다. 터미널 탭은 탭 아래 상태 줄에, 원격 화면 프로필은 작업 공간 상태 줄에, SSM 터널은 실패한 터널 행에 단추를 둔다. 판별 문자열은 `app/src/features/ssm/ssoLogin.tsx`의 `SSO_LOGIN_REQUIRED` 한 곳에서 정의한다. Rust의 `start_error(CliError::SsoLoginRequired)`와 같은 값인지 Rust 시험이 확인한다.

호출 형식은 `invoke("ssm_target_relogin", { targetId, requestId })`이다. `requestId`는 프런트가 만든 UUID이며 성공 값은 `"valid"` 또는 `"loggedIn"`이다. Rust는 `targetId`로 연결 저장소를 읽어 SSM 대상의 범위, SSH 대상의 `transport: ssm`, RDP·VNC의 `route: ssm`에서만 프로필과 리전을 고른다. 그 밖의 대상은 확인 호출 전에 거부한다. 직접 SSO 프로필이나 `aws login` 프로필이 아니면 `SsoLoginNotApplicable`로 거부한다.

1. 선택한 프로필의 로그인 설정(직접 SSO 설정 또는 `login_session`)을 읽는다.
2. 그 설정으로 `aws configure export-credentials`와 `aws sts get-caller-identity`를 실행해 신원을 확인한다. 노드 조회는 하지 않는다.
3. 확인 결과가 `SsoLoginRequired`일 때만 `relogin_saved`로 SSO는 `aws sso login --profile <profile>`, `aws login` 프로필은 `aws login --profile <profile> --region <region>`을 실행한다. 1단계의 설정이 바뀌었으면 로그인하지 않는다. 확인이 성공하면 로그인 없이 `"valid"`를 반환하고, 다른 오류는 그대로 반환한다.

같은 프로필이나 같은 로그인 세션(SSO 세션 또는 시작 URL, `login_session`)의 로그인은 하나만 실행한다. 진행 중에 다시 요청하면 `AWS 로그인 진행 중`으로 거부한다. `invoke("ssm_target_relogin_cancel", { requestId })`는 해당 요청만 취소한다. 기본 창의 문서 전환·창 종료·앱 종료에서는 Rust가 모든 로그인을 취소한다. 두 명령은 로컬 `main` 웹뷰의 `local-ssm-login` 권한에만 등록한다.

성공하면 같은 대상을 다시 연다. 터미널은 세션 세대를 올려 새 세션을 시작하고, 원격 화면은 같은 프로필의 경로를 같은 위치에 다시 열고, 터널은 그 탭에서 시작한 같은 요청을 다시 승인받아 시작한다. 진행 중에는 `AWS 로그인 중`, 실패하면 `AWS 로그인 실패: <오류>`를 표시한다. 로그인 외 사유로 열기에 실패한 터미널 탭에는 `다시 연결` 단추(`RotateCcw`)를 둔다. sudo 승격 탭은 제외한다.

격리 시험: `cargo test --manifest-path app/src-tauri/Cargo.toml ssm::target_login`, `npx vitest run src/features/terminal/TerminalView.sso.test.tsx src/features/tunnels/TunnelTab.test.tsx`.

### `aws login` 프로필

AWS CLI 2.32 이상의 `aws login`이 만든 프로필(`login_session`과 선택적 `region`만 있는 프로필)을 SSM 셸, SSH-over-SSM, SSM 경로의 RDP·VNC, SSM 포트 전달에서 쓴다. `login_session`이 `arn:`으로 시작하지 않거나, `aws_*`·`sso_*`·`credential_process`·`credential_source`·`source_profile`·`role_arn`·`web_identity_token_file` 키가 함께 있으면 지원하지 않는 프로필로 거부한다. S3 저장소는 `aws login` 프로필을 받지 않고 `S3는 aws login 프로필 미지원`을 표시한다. AWS CLI가 2.32.0보다 낮으면 `aws login` 프로필의 내보내기와 로그인을 `SSM: AWS CLI 업그레이드 필요 (2.32.0 이상)`으로 거부한다.

- **자격 내보내기.** 임시 홈의 스냅샷은 `login_session`과 `region`만 담는다. 프로필에 리전이 없으면 대상 리전을 넣는다. CLI는 자격을 갱신할 때 새 갱신 토큰을 캐시에 다시 쓰므로, 캐시를 복사하지 않고 `AWS_LOGIN_CACHE_DIRECTORY`로 사용자 로그인 캐시(`AWS_LOGIN_CACHE_DIRECTORY` 설정값, 없으면 `~/.aws/login/cache`)를 가리킨다. 앱 안의 내보내기는 같은 `login_session`끼리 한 번에 하나씩 실행해 같은 갱신 토큰으로 동시에 갱신하지 않는다. 잠금은 `export-credentials` 동안만 잡고, 기다리는 중에도 취소된다.
- **만료 판정.** `Error loading login session token: `으로 시작하는 오류(캐시 없음·필드 누락·키 손상), `Your session has expired. Please reauthenticate using 'aws login'.`, 암호 변경 오류를 `SsoLoginRequired`로 분류한다.
- **장시간 세션.** 내보낸 자격은 `aws login` 15분, SSO 역할은 역할 세션 시간 동안만 유효하다. 탭이나 포트 전달을 닫을 때와 종료를 다시 확인할 때 남은 수명이 2분보다 짧으면 같은 프로필로 다시 내보내고, 호출자 ARN이 시작 때와 같을 때만 새 자격으로 종료를 확인한다.
- **재로그인.** 같은 스냅샷과 사용자 로그인 캐시로 `aws login --profile <profile> --region <region>`을 실행한다. 리전을 넘겨 CLI의 대화형 리전 질문을 막는다. 다른 계정으로 로그인하면 CLI가 프로필 덮어쓰기를 묻고, 입력이 닫혀 있으므로 저장 없이 실패한다.
- **실기 확인(2026-11-24).** 루트 `aws login` 프로필이 만료된 상태에서 앱 경로가 `LoggedIn`과 이어지는 `Valid`를 반환했다. 같은 프로필로 `tunnels::ssm::tests::live`의 두 시험이 앱 내보내기 경로로 통과했다.

### 정적 키·`credential_process`·역할 프로필

설정 파일이나 공유 자격 파일에 다음 중 하나만 있는 프로필을 SSM과 S3에서 쓴다. 종류는 위에서부터 정한다.

- 역할: `role_arn`과 `source_profile`.
- `credential_process`: `credential_process`(`source_profile` 없음).
- 액세스 키: `aws_access_key_id`와 `aws_secret_access_key`(`source_profile` 없음).

`sso_*`, `login_session`, `credential_source`, `web_identity_token_file`이 함께 있거나 값이 비어 있으면 지원하지 않는 프로필이다. `mfa_serial`이 있는 프로필은 목록에 남고, 고르면 명령을 실행하지 않고 `InteractiveRequired`로 끝난다.

**신뢰 경계.** 이 종류는 임시 홈의 스냅샷 대신 사용자 실제 설정으로 자격을 내보낸다.

- 격리 홈 밖에서 실행하는 호출은 `aws configure export-credentials --profile <profile> --format process` 하나다. `AWS_CONFIG_FILE`·`AWS_SHARED_CREDENTIALS_FILE`에는 프로필 목록을 읽은 경로(설정값, 없으면 `~/.aws/config`·`~/.aws/credentials`)를 명시하고, 상속한 `AWS_*` 중 `ssm/cli.rs`에 지정한 변수(프로필·키·토큰·엔드포인트 재정의 등)를 지운다. `AWS_CA_BUNDLE`처럼 목록에 없는 변수는 그대로 남는다. 입력은 닫혀 있고 한도는 30초(S3 경로는 20초)다. 이 호출은 Windows 작업 개체(Unix는 새 프로세스 그룹)에 넣어, 한도를 넘기거나 취소되거나 실패하면 `credential_process`가 띄운 손자 프로세스까지 끝낸다. 성공하면 도구가 띄운 브라우저 로그인 창이나 자격 캐시 데몬은 남긴다. 계정 불일치가 난 S3 탭은 다시 열 때까지 내보내기를 다시 실행하지 않는다. 한도를 넘기면 입력을 기다린 것으로 보고 `InteractiveRequired`를 반환한다.
- `credential_process`에 적힌 명령과 `source_profile`이 가리키는 공급자는 사용자 권한으로 실행된다. 사용자가 터미널에서 `aws --profile <profile>`을 실행할 때와 같은 범위다.
- 그 뒤의 신원·노드 조회, PTY의 CLI와 플러그인, 종료 확인은 내보낸 자격만 자식 환경으로 받고 `AWS_CONFIG_FILE`·`AWS_SHARED_CREDENTIALS_FILE`은 빈 장치다. 액세스 키 프로필에서는 장기 키가 이 자식 환경에 실린다. 앱은 키를 파일·설정·로그·WebView에 쓰지 않는다. 역할 프로필은 AWS CLI가 사용자 캐시(`~/.aws/cli/cache`)에 역할 임시 자격을 남긴다.
- 내보낸 자격에 `SessionToken`이 없거나 비어 있으면 `AWS_SESSION_TOKEN`을 넣지 않는다. `Expiration`이 없으면 만료 검사를 통과하고 세션 중 갱신하지 않으며, 세션을 시작할 때마다 다시 내보낸다. 만료 시각이 있으면 다른 종류와 같이 남은 수명이 2분보다 짧을 때 다시 내보내고 호출자 ARN이 같을 때만 바꾼다.
- 다시 로그인은 해당하지 않는다(`SsoLoginNotApplicable`).
- 프로필 목록을 읽을 때는 파일만 해석하고 `credential_process`를 실행하지 않는다. 내보내기는 프로필 선택(노드 조회), 연결 시험, 저장 대상 열기, 터널 시작 때 실행한다. 자동 시작 터널은 문서를 열 때(앱 시작, 페이지 다시 읽기), 열린 S3 탭은 15분마다, SSM 세션은 만료 2분 전에 사용자 동작 없이 실행한다.

**신원 고정.** 저장된 SSM 대상을 열 때 노드를 조회한 STS 계정을 연결 시험에서 기록한 계정(`tested_account_id`)과 대조하고, 다르면 `CallerChanged`로 끝난다. S3 대상은 STS 계정이 다르면 `AccountMismatch`다. S3는 같은 공급자를 15분마다, 만료 시각이 있으면 그 1분 전에 다시 내보내고, 그때마다 STS 계정을 다시 대조한다. S3 경로의 내보내기 한도는 20초로, S3 열기 전체 한도(25초)보다 짧아 입력 대기가 `입력이 필요한 AWS 프로필`로 보인다. 경로별로 신원을 맡는 장치는 다음과 같다. 기록한 계정(`tested_account_id`)은 순수 SSM과 S3 대상에만 있다.

| 경로 | 신원 |
|---|---|
| 터미널 SSM | 시작 때 STS 계정과 기록한 계정 대조, 갱신 때 호출자 ARN 전체 비교 |
| 순수 SSM 터널 | 시작 때 STS 계정과 기록한 계정 대조 |
| S3 | 열 때와 다시 내보낼 때마다 STS 계정과 기록한 계정 대조 |
| SSH over SSM 터미널·SFTP·터널 | 호스트 키 핀과 인스턴스 ID |
| RDP(SSM 경로) | TLS 인증서 지문 핀과 인스턴스 ID |
| VNC(SSM 경로) | 인스턴스 ID |

인스턴스 ID는 계정 사이에 겹치지 않으므로, 다른 계정 자격으로 열면 `TargetNotConnected`로 끝난다.

세션 중 갱신은 호출자 ARN 전체(역할 세션 이름 포함)가 같을 때만 새 자격을 받는다. `role_session_name`이 없는 역할 프로필에서 AWS CLI가 세션 이름을 새로 만들면 새 자격을 받지 않고, 그 종료 확인은 `종료 확인 불가`로 끝난다(`ssm/session.rs`의 `adopt`).

격리 시험: `cargo test --manifest-path app/src-tauri/Cargo.toml ssm::profile ssm::session ssm::tests storage`.

### 연결 프로필과 시험 자격

세션 편집 창의 `AWS SSM` 방식은 AWS 프로필(SSO, `aws login`, 액세스 키, `credential_process`, 역할), 리전, 온라인 노드를 선택한다. 리전을 수정한 뒤에는 `리전 적용`을 눌러 새 범위에서 노드를 다시 선택해야 시험하거나 저장할 수 있다. 프로필·리전·노드를 바꾸면 이전 시험과 저장 자격이 취소된다. 시험 실패 후에도 선택한 값은 남는다. 저장된 세션을 편집하면 새 노드를 고르기 전까지 저장된 AWS 프로필, 리전, 인스턴스 ID를 표시하고 그대로 둔다.

저장 스키마는 버전 1을 유지한다. 대상은 기존 `id`, `groupId`, `displayName`과 다음 두 방식 중 하나로 구성한다.

- 로컬: `defaultMethod: "local"`, `local: { shell, startDirectory }`.
- SSM: `defaultMethod: "ssm"`, `ssm: { profile, region, instanceId }`.

Rust는 두 방식이 섞인 레코드와 비밀·실행 파일·임의 인자 등 정의되지 않은 필드를 거부한다. 편집 창은 [C01 시험·저장 IPC](01-profiles.md#세션-편집-창-ipc)를 그대로 사용한다. 현재 초안의 실제 연결 시험이 성공하면 확인한 계정 ID와 함께 티켓으로 저장하고, 시험하지 않으면 입력 검증만 거쳐 저장한다. 저장된 SSM 행을 열 때 `terminal_open`의 연결 인자는 `targetId`뿐이며, Rust가 파일에서 대상의 방식을 다시 읽는다.

선택한 직접 SSO 프로필에서 허용된 설정만 담은 임시 스냅샷을 만든다. sso-session의 `sso_registration_scopes`도 스냅샷에 넣어, 재로그인이 갱신 토큰을 받는 등록을 유지한다. 스냅샷에 자격 증명이나 토큰을 담지 않는다. CLI가 내보낸 동일한 임시 자격을 신원·노드 조회, PTY의 CLI와 그 플러그인, 소유 세션 종료 확인에 사용한다. 자격은 자식 환경으로만 전달한다.

### 연결 준비와 종료 확인 IPC

`terminal_open`이 PTY ID를 발급하면 SSM은 해당 ID의 `terminal_start`를 받은 뒤에 시작한다. SSM의 시작 응답은 로컬 PTY 부착을 뜻한다. 출력 채널은 `{ "kind": "connecting" }`에 이어, 공식 조회에서 Reason·Owner·Target이 일치하는 단일 세션의 `Connected`를 확인한 뒤 `{ "kind": "ready" }`를 보낸다. 프런트는 시작 요청 후 VT 응답과 출력 ACK를 전달하고, `ready` 전 사용자 입력과 붙여넣기는 폐기한다. 로컬 탭은 기존대로 시작 응답을 준비 기준으로 사용한다.

연결 시험은 공식 준비 확인 후 Linux 셸 표식과 종료 코드 0을 확인하고, 원격 종료까지 확인한 뒤 C01 저장 자격을 발급한다. `terminal_close({ id })`와 `connection_test_cancel({ run })`에서 `null`은 정리 완료를 뜻한다. 로컬 자식 회수와 원격 종료 확인은 별도 상태이며, 원격 미시작이면 원격 정리가 필요 없다. SSM의 탭이나 편집 창은 응답을 기다리고, 종료 미확인 시 `종료 확인 불가: <대상>`과 다시 확인하는 동작을 남긴다. 로컬 시험의 취소 대기 제한은 2초를 유지한다.

PTY 생성이나 CLI 실행 자체가 실패했거나 CLI가 `StartSession`의 확정 거부를 반환하면 원격 정리를 건너뛴다. 시작 결과를 판별할 수 없는 CLI·플러그인 종료는 History 확인으로 넘어가며, 빈 조회 결과만으로 정리 완료 처리하지 않는다.

준비·종료 확인의 개별 조회가 2초 안에 끝나지 않으면 전체 제한 안에서 읽기만 재시도한다. 소유권이 확인된 원격 세션에만 한 번 종료 요청을 보내며, `Terminating` 또는 빈 History에는 읽기만 반복한다. 같은 문서에서 같은 앱 세션 ID나 시험 실행으로 다시 확인할 때도 History만 읽는다. 임시 자격이 만료되거나 권한이 거부되면 다른 자격으로 전환하지 않는다.

확인된 자연 종료는 자격이나 세션 객체 없이 결과만 보존한다. 같은 문서에서 탭을 닫거나 문서가 종료되면 그 기록을 회수한다.

Windows에서는 시작 직후 전용 Job에 프로세스를 배정한다. 직접 실행한 CLI의 종료만 확인 결과에 포함하며, Job 배정 전에 생성된 자손의 회수 여부는 미확인이다.

**로컬 신뢰 경계:** Windows에서는 현재 사용자 전용 보호 DACL로 임시 홈을 만들고, 캐시는 이 권한을 상속한다. 설치된 AWS CLI와 Session Manager 플러그인의 파일·디렉터리 ACL을 검사해 다른 일반 계정이 실행 파일이나 검색 경로를 바꿀 수 있으면 시작을 거부한다. Linux에서는 root 소유와 쓰기 권한을 검사한다. 관리자 업데이트나 같은 계정의 프로세스가 검사와 실행 사이에 설치 경로·파일을 바꾸는 경합은 이 검사의 범위 밖이다.

**지원 CLI 배치:** 공식 AWS CLI v2의 PyInstaller `onedir` 배치만 지원한다. `aws`/`aws.exe` 옆에 `base_library.zip`, `awscli/data`, `awscli/botocore/data`가 있어야 한다. 검사 범위는 동봉 런타임 트리와 실행 경로를 보호하는 조상이며, 전체 PATH와 사용자 홈은 제외한다. 필요한 표식이 없거나 동봉 파일·디렉터리의 권한이 안전하지 않으면 `InvalidConfiguration`을 반환한다.

**완료 증거:** `Windows SSM T1 / Ubuntu SSM T1 / Windows T3 / Ubuntu T3` 네 결과에 OS·WebView·입력기·CLI/플러그인 버전과 실제 관찰을 적는다. T3에는 실패별 화면 상태와 편집 창 시험·탭별 세션 정리 근거를 포함한다. 계정·노드·세션 ID는 일관된 별칭으로 가리고 토큰·로그인 URL은 제외한다. 접근할 수 없는 조합은 `미실행(사유)`, macOS는 후속 실기기 검증이다.

참고: [Session Manager 시작](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-sessions-start.html) · [세션 상태 조회](https://docs.aws.amazon.com/cli/latest/reference/ssm/describe-sessions.html)
