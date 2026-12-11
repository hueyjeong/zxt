# R01 탭이 소유하는 SSH·SSM 터널

선행: F02, F03

사용자 결과: 사용자는 연결 탭에서 전달 방향, 양 끝점, 이 터널을 쓰는 탭을 확인한다. 마지막 소유 탭을 닫으면 앱이 연 터널만 종료된다.

준비물: Windows 11과 Ubuntu 24.04 GNOME Wayland의 OpenSSH, 호스트 키를 확인한 비운영 SSH 계정, AWS CLI와 Session Manager 플러그인, 포트 전달이 승인된 비운영 프로필·리전·관리 노드. 전달 양 끝에서 시험 문구를 돌려줄 서비스와 닫아도 되는 탭 두 개를 준비한다. 아래 명령은 구현 시점에 `app/`에서 사용한다.

## 인수 조건

- Given 같은 터널을 쓰는 A·B와 다른 터널 C / When A를 닫고 B에서 시험 요청을 보낸 뒤 B도 닫는다 / Then 첫 요청은 응답하고 두 번째 닫기 후 해당 수신 포트와 앱 소유 세션이 정리된다. C는 계속 응답한다.
- Given 다른 프로그램이 시험 포트를 점유 / When 같은 포트로 새 전달을 요청 / Then 충돌한 수신 측·포트를 표시하며 기존 프로그램은 원래 응답을 반환한다. 그 포트에 접속할 수 있다는 사실만으로 새 터널을 준비 완료로 표시하면 실패다.
- Given 열린 터널 두 개 / When 하나의 앱 소유 전달 프로세스를 강제로 종료 / Then 해당 소유 탭만 끊김으로 바뀐다. 이미 닫은 탭의 늦은 종료 이벤트가 새 탭을 끊으면 실패다.

## 구현 순서

1. **Red.** `app/src-tauri/src/tunnels/`에서 네 전달 방식의 인자 구성, 바인드 실패, 소유 탭 마지막 해제, 생성 도중 닫기·중복 닫기를 표 기반 Rust 테스트로 작성한다. `app/src/features/tunnels/`에는 준비 중·준비됨·실패를 구분하는 Vitest를 둔다.
2. **Green — 방향.** [OpenSSH](https://man.openbsd.org/ssh) 자식은 셸 문자열이 아닌 인자 배열로 실행한다. `-N`과 `-o ExitOnForwardFailure=yes`를 사용한다. `-L`은 로컬 루프백 수신 → SSH 서버에서 시험 서비스로 접속, `-R`은 SSH 서버 루프백 수신 → 클라이언트 쪽 시험 서비스로 접속, `-D`는 로컬 루프백 SOCKS 수신 → SSH 서버에서 클라이언트가 지정한 목적지로 접속이다. 동적 전달 화면에는 고정 목적지 대신 SOCKS를 표시한다. 기존 호스트 키·인증 경계를 사용하고 원격 수신도 승인된 인터페이스인지 확인한다.
3. **Green — SSM.** [Session Manager 문서](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-sessions-start.html)의 `aws ssm start-session`에 선택한 프로필·리전·관리 노드 및 `AWS-StartPortForwardingSession`을 넘긴다. `localPortNumber`는 로컬 수신, `portNumber`는 노드의 서비스 포트다. 노드에서 다른 호스트로 전달할 때는 `AWS-StartPortForwardingSessionToRemoteHost`에 `host`를 더한다. `host`는 DNS 이름 또는 IP 리터럴만 받고 공백·쉼표·`=`·제어 문자를 거부한다. 두 문서 모두 같은 프로필·리전·노드 승인 범위를 대조한다. 로컬 포워딩만 제공한다. CLI·플러그인 누락, 인증 만료, 문서 실행 거부, 목적지 거부를 나눠 표시한다. 서비스 로그인을 SSM 승인으로 대체하지 않는다.
4. **Green — 수명.** Rust가 발급한 ID에 생성 프로세스 핸들·SSM 세션 ID·소유 탭 집합을 묶는다. 각 요청에서 창과 탭의 소유권을 확인한다. 자식의 실제 준비 결과와 종료를 관찰한다. 사전 포트 검사만 믿지 말고 시작 중 바인드 실패도 처리한다. 수신 준비와 목적지 서비스의 실제 응답을 구분한다. 마지막 해제·창 종료 때 소유 자식과 플러그인을 정리하고 해당 SSM ID의 종료를 확인한다. 포트/PID 검색으로 다른 프로세스를 종료하지 않는다.
5. **자동 검증.** `cargo test --manifest-path src-tauri/Cargo.toml tunnels`와 `npx vitest run src/features/tunnels`에서 실제 실행한 사례 수를 기록한다. 로컬 수신기를 먼저 열어 바인드 충돌 후에도 기존 응답이 살아 있는지 검사한다.
6. **실기기 시연(T5 터널).** 두 OS에서 `-L`과 SSM은 로컬에서, `-R`은 원격 수신 측에서, `-D`는 SOCKS를 지정한 시험 클라이언트에서 승인된 목적지의 고유 문구를 읽는다. 같은 터널의 탭 닫기, 다른 터널의 강제 종료, 포트 충돌을 인수 조건대로 반복한다. OS·도구 버전·방향·익명화한 끝점·탭별 전후 응답·마지막 포트 해제와 SSM 종료 결과를 남긴다. 자원 부재는 `미실행(사유)`이다. 이 기록은 RDP·VNC 화면 시험과 별도다.

## 현재 연결 범위

- 왼쪽 트리의 저장된 SSH 연결(직접 또는 SSM 경유)에서 **터널 열기**를 선택한다. Rust는 승인한 연결과 포트를 다시 확인하고, 마지막 소유 탭의 닫기에서만 해당 자식을 종료한다. 종료를 확인하지 못하면 같은 탭에서 다시 확인한다.
- 직접 SSH의 `-L`과 `-D`를 지원하며, `-R`은 루프백 수신을 검증할 수 있는 Linux 경로에서 제공한다. Windows `-R`은 시작 전에 차단한다.
- **SSH-over-SSM.** 터미널과 같은 부품을 쓴다. `open_ssh_forward`가 노드의 SSH 포트를 루프백 빈 포트로 열고 ssh 자식은 `127.0.0.1:<전달 포트>`로 접속한다(`HostKeyAlias`로 원래 대상의 핀 검증). 방향 규칙은 직접 SSH와 같다. 시작 순서: 문서 잠금 안에서 검사와 `approving` → 잠금 밖에서 지문(핀이 있으면 핀, 없으면 `saved_trusting`이 전달을 열고 `Via::Forward(port)`로 첫 연결 확인, 그 접속 계획을 보관) → 승인 창 → 잠금 안에서 revision 대조와 `starting` 등록. 핀이 있으면 전달은 항목별 작업이 잠금 밖에서 연다(최대 60초, 탭 닫기가 취소). 준비 중 행은 `SSM 전달 준비 중`이다. 핀이 없으면 승인 전에 SSM 세션 1개(CloudTrail `StartSession`)와 인증 없는 SSH 키 교환 1회(사용자 `zxt-host-key`)가 노드에 기록된다. 이 준비는 문서가 끝나면 취소된다. 핀이 없는 자동 시작은 `호스트 키 확인 필요`로 끝난다. 거부·대상 변경·준비 중 닫기는 연 전달을 닫는다. 종료는 ssh 자식 다음 전달 순서다.
- 전달에 쓰는 SSH 대상의 인증은 Agent, 키 파일, 저장된 비밀번호다. Agent·키 파일 전달은 `BatchMode=yes`로 입력을 기다리지 않는다. 저장된 비밀번호 전달은 `BatchMode`를 넣지 않고 `NumberOfPasswordPrompts=1`과 강제 askpass(`SSH_ASKPASS`, `SSH_ASKPASS_REQUIRE=force`)로 OS 자격 증명 저장소의 비밀번호를 한 번만 넘기며, 그 교환은 전달 자식과 함께 정리한다([F01](../03-files/01-ssh.md)). 원격 화면의 SSH 경로도 같은 규칙을 따른다.
- `-L`에서 RDP/VNC로 승인한 서비스가 SSH 서버의 `127.0.0.1` 또는 `::1`에 있다면 준비된 행에서 해당 원격 화면을 열 수 있다. 원본 터널 탭을 닫아도 화면 탭이 연결을 소유하면 전달은 이어지며 마지막 소유 탭에서 종료한다.
- 저장된 RDP·VNC 프로필의 SSH 경로는 같은 `-L` 전달을 열고 준비된 전달로 원격 화면 탭을 연다(`openDesktopProfile`). 목적지는 SSH 서버의 `127.0.0.1:포트`다.
- 격리 Ubuntu에서 OpenSSH `-L`·`-R`·`-D`의 실제 응답, 마지막 소유자 종료, 포트 충돌과 늦은 닫기를 확인했다. Windows와 네이티브 Ubuntu의 T5 전체는 미실행이다.

## SSM 포트 전달

- **시작 지점.** 왼쪽 트리의 저장된 SSM 대상에서 **터널 열기**를 고른 뒤 수신 포트, 원격 호스트(비우면 노드 자신), 목적지 포트, 서비스(TCP·RDP·VNC)를 입력한다. 저장된 RDP·VNC 프로필의 SSM 경로는 프로필 자신을 경로 대상으로 같은 실행 경로를 연다. RDP는 프로필의 TLS 인증 이름(DNS 이름 또는 IP 주소)을 노드에서 접속할 원격 호스트로 쓰고(`AWS-StartPortForwardingSessionToRemoteHost`), VNC는 노드 자신의 서비스만 연다(`AWS-StartPortForwardingSession`).
- **승인 범위.** `tunnel_start`의 `{ direction: "ssm", listen, port, host?, protocol? }`는 Rust가 저장 파일에서 다시 읽은 프로필·리전·노드와 대조한다(`SsmPlan`). 원격 화면 프로필에서는 포트·호스트·서비스가 저장 값과 같아야 한다. VNC는 원격 호스트를 받지 않는다. `host`는 DNS 이름 또는 IP 리터럴만 받고 공백·쉼표·`=`·제어 문자를 거부한다. 네이티브 승인 창에 프로필·리전·노드·문서·매개변수·경로를 표시하고, 승인 후 저장 기록이 바뀌었으면 시작하지 않는다.
- **자격 경계와 실행.** 승인 뒤 기록은 `starting`으로 등록되고 작업자가 C02와 같은 경로로 준비한다: `aws configure export-credentials`로 SSO 자격을 내보내고(만료 시 `SSM: AWS 재로그인 필요`), `describe-instance-information`으로 노드의 `Online`을 확인하고, 공식 플러그인 경로와 버전을 검사한다. 실행은 `aws ssm start-session --region … --output json --target <노드> --reason <요청별 난수> --document-name <문서> --parameters <매개변수>`이며 `--profile`을 넣지 않는다. 자격은 격리한 CLI 홈과 환경 변수로만 전달하고, 엔드포인트·프로필 재정의 환경 변수는 제거한다. 탭이 닫히면 준비를 취소하고 자식을 만들지 않는다.
- **프로세스 구조.** PTY 대신 파이프(stdin 없음, stdout·stderr 판독)로 실행한다. Windows는 aws.exe를 생성 직후 `KILL_ON_JOB_CLOSE` 작업 개체에 넣어 그 자식인 session-manager-plugin.exe까지 묶는다. Linux·macOS는 aws CLI를 새 프로세스 그룹의 리더로 실행한다.
- **준비 판정.** 플러그인 stdout에서 `Starting session with SessionId: <id>` → `Port <n> opened for sessionId <id>.` → `Waiting for connections...`의 순서를 확인한다. 준비 전에 다른 문장이 오거나 세션 ID가 다르면 실패다. 그 뒤 `DescribeSessions`에서 Reason·Owner·Target이 일치하는 단일 `Connected` 세션의 ID가 출력의 ID와 같고, 출력의 포트가 승인한 `127.0.0.1` 수신 포트와 같을 때만 `수신 준비됨`으로 바꾼다. 60초 안에 확인하지 못하면 실패이며, 문구에 멈춘 단계(`플러그인 출력`, `세션 소유 확인`, `수신 소켓`)와 경과 초를 넣는다. 순수 SSM 터널 폼은 `-L`만 둔다. 수신 준비는 목적지 서비스의 응답과 별개이며, 목적지 거부는 그 연결을 연 화면 탭이나 클라이언트에서 드러난다.
- **실패 구분.** 사전 bind 검사와 플러그인의 bind 실패 출력은 `로컬 수신 주소 사용 중`, StartSession 거부는 `포트 전달 문서 실행 권한 거부`(문서 ARN이 들어 있는 접근 거부)·`권한 거부`·`포트 전달 문서 실행 거부`(`InvalidDocument` 등)·`자격 증명 만료`·`노드 연결 불가`, 출력 형식 불일치는 `SSM 플러그인 출력 형식을 확인할 수 없습니다`, 세션 소유권 불일치는 `SSM 세션 소유권 확인 불가`, `DescribeSessions` 권한 거부는 `IAM 권한 거부: ssm:DescribeSessions`, 준비 전 종료는 종료 코드와 함께 표시한다. 준비 뒤 종료는 `끊김`이다.
- **수명과 정리.** Rust 터널 ID에 aws 자식 핸들, 프로세스 트리, 플러그인이 출력한 SSM 세션 ID, 소유 탭 집합을 묶는다. 마지막 소유 탭 해제·창 종료·문서 전환 때 작업 개체 종료(Windows) 또는 그룹 신호(Unix)로 이 트리만 정리하고, 리더 회수와 트리가 빈 것을 확인한다. Unix는 리더를 회수하기 전에만 그룹 신호를 보낸다. 포트나 PID 검색으로 다른 프로세스를 종료하지 않는다. 세션이 시작된 경우 같은 요청의 세션만 `terminate-session`과 History 조회로 별도 작업자에서 닫고, 확인하지 못하면 대상 노드를 로그에 남긴다.
- **원격 화면.** 준비된 SSM 행의 `desktop`은 RDP 원격 호스트면 `{ host: TLS 인증 이름, port }`, 노드 자신이면 `{ host: "127.0.0.1", port }`다. TLS 인증 이름은 DNS 이름 또는 표준 표기의 IP 주소(`10.0.1.25`, `2001:db8::25`)다. `0.0.0.0/8`, `::`, IPv4 매핑 IPv6(`::ffff:10.0.0.1`)는 서버 신원이 될 수 없어 프로필 저장과 연결 모두에서 거부한다. 화면 탭은 같은 `preflight_desktop`·`open_desktop`으로 승인 당시의 저장 SSM 기록과 목적지를 다시 대조하고, 받아들인 쪽 소켓을 이 트리의 프로세스가 소유하는지 확인한 연결만 인계받는다(Windows 작업 개체의 프로세스 목록, Linux `/proc`의 자손).
- **검증 상태.** 가짜 CLI·플러그인 트리로 준비 판정, 수신 포트 불일치, 소유권 불일치, 문서 거부, bind 실패, 출력 형식 오류, 트리 정리와 바이트 왕복을 자동 시험한다. 이 PC의 실제 AWS CLI로 SSO 만료 상태가 `SSM: AWS 재로그인 필요`로 구분되는 것을 확인했다. 실제 SSM 노드(Agent 3.3, Windows 플러그인 1.2.896.0)에서 앱 경로의 포트 전달이 8 MiB 왕복 3회의 SHA-256을 보존하고 닫은 뒤 세션이 `Terminated`가 되는 것을 무시 시험 `tunnels::ssm::tests::live::live_port_forward_preserves_bytes`로 확인했다. 이 PC에서는 공식 CLI 단독 실행에서도 플러그인이 `Starting session` 뒤 준비 출력 없이 멈추거나 `listen`이 WSAEFAULT(10014)로 실패하는 경우가 있어, 앱은 준비 한도(60초) 뒤 실패로 끝내고 세션을 닫는다.

## 저장 터널(왼쪽 레일)

- **화면.** 왼쪽 레일 `터널`(`ArrowLeftRight`)이 저장 터널 보기를 연다. 머리글 `터널`과 `터널 추가`, 폼 `접속 정보`·`IP`·`원격 포트`·`로컬 포트`·`자동 시작`·`저장`/`취소`, 행 `대상 이름 · 127.0.0.1:로컬 → IP:원격`과 상태, `켜기`/`끄기`·`수정`·`삭제`를 둔다. 실행 중에는 `수정`을 막는다. `삭제`는 대상과 `삭제`·`취소`만 있는 확인 창을 거친다. 상태는 1초마다 `tunnel_saved_list`로 읽는다.
- **대상.** SSH(Agent·키 파일·저장된 비밀번호, 직접 또는 SSM 경유)와 SSM 대상만 고른다. 직접 입력 비밀번호, SSM 경로의 RDP·VNC 프로필은 제외한다. SSH-over-SSM 저장 터널의 승인 설명은 핀이 있으면 AWS를 부르지 않고, 없으면 전달을 열어 키를 고정한 뒤 닫는다. 자동 시작은 대상마다 `starting`까지 진행하고 전달 준비는 대상별 작업이 동시에 한다. SSH는 `-L` 고정이고 수신 주소는 `127.0.0.1`이다. SSM은 IP가 `127.0.0.1`·`localhost`면 `AWS-StartPortForwardingSession`, 그 밖이면 `AWS-StartPortForwardingSessionToRemoteHost`다.
- **저장 파일.** `tunnels.json` `{ version: 1, tunnels: [{ id, targetId, host, remotePort, localPort, autoStart, approval }] }`. 쓰기는 `connections.lock` 아래에서 `tunnels.json.tmp`에 쓰고 기존 파일의 DACL을 옮긴 뒤 원자 교체한다(`connections::with_config_files`). 읽을 수 없는 파일은 `tunnels.bad.json`으로 백업하고 빈 목록으로 다시 쓴다.
- **승인 지문.** `tunnel_saved_save`는 새 터널이거나 지문 요소가 바뀐 수정에서 기존 `SSH 터널 승인` 창(`confirm_tunnel`)을 한 번 띄우고, 승인한 요소의 SHA-256을 `approval`에 저장한다. 서버 키가 고정되지 않았으면 먼저 `SSH 서버 키 확인` 창으로 고정한다. 요소는 SSH `(targetId, host, remotePort, localPort, 대상 revision, 고정 호스트 키 지문)`, SSM `(targetId, host, remotePort, localPort, profile, region, instanceId)`다. `자동 시작`만 바꾼 수정은 묻지 않는다. 시작할 때 요소를 다시 계산해 같으면 확인 없이 시작하고, 다르면 시작하지 않고 `승인 필요`로 둔다. `수정`에서 다시 저장해 승인하면 풀린다.
- **수명.** 저장 터널은 main 문서의 `TunnelTabs`에 합성 탭 `saved:<id>`로 등록해 탭·터널 상한 32와 승인 표시(`approving`)·닫기 게이트를 다른 터널 탭과 함께 쓴다. `끄기`·`삭제`·앱 종료·페이지 재적재에서 정리되고, 트레이로 창을 숨긴 동안에는 유지된다. `tunnel_saved_autostart`는 Workspace가 마운트될 때 불리며 문서(epoch)마다 한 번만 `자동 시작` 터널을 켠다.
- **상태.** `꺼짐`·`시작 중`·`수신 준비됨`·`승인 필요`·`대상 없음`·`실패: <사유>`. 수신 주소 충돌은 `실패: 포트 사용 중`으로 줄여 보인다.
- **IPC.** `tunnel_saved_list {}`, `tunnel_saved_save { tunnel: { id|null, targetId, host, remotePort, localPort, autoStart } }`(취소하면 `null`), `tunnel_saved_delete|start|stop { id }`, `tunnel_saved_autostart {}`. main 창만 받는다.
- **검증 상태.** `cargo test --lib tunnels`의 `tunnels::saved`·`tunnels::ipc::tests::saved_*`와 `src/features/tunnels/SavedTunnels.test.tsx`로 자동 시험한다. 실서버 E2E 3(비밀번호 프로필 켜기·응답·끄기·수정·삭제, 자동 시작 후 무확인 `수신 준비됨`)은 미실행이다.