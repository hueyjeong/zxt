use super::*;

/// 저장 비밀번호 전달은 배치 모드 없이 askpass 한 번만 묻고, 키 인증 전달은 배치 모드를 유지한다.
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn saved_password_forward_prompts_once_without_batch_mode() {
    use crate::ssh::{ApprovedHost, Authentication, Endpoint, Transport, TrustStore};
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
    const SHA: &str = "SHA256:UCUiLr7Pjs9wFFJMDByLgc3NrtdU344OgUM45wZPcIQ";
    let root = tempfile::tempdir().unwrap();
    let store = TrustStore::create(&root.path().join(crate::ssh::TRUST_DIRECTORY)).unwrap();
    let endpoint = Endpoint::new("dev.example.test", 2222).unwrap();
    let approved = ApprovedHost::confirm(&endpoint, &endpoint, SHA).unwrap();
    store.register(&approved, KEY).unwrap();
    let name = crate::secrets::name("ssh-server", "dev.example.test", 2222, "deploy");
    let args = |auth| {
        let plan = ConnectionPlan::prepare(&store, &approved, "deploy", Transport::Direct, auth).unwrap();
        let (command, _) = base_command(&plan).unwrap();
        let args: Vec<String> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let environment: Vec<_> = command.get_envs().map(|(key, value)| (key.to_owned(), value.map(ToOwned::to_owned))).collect();
        (plan.saved_password(), args, environment)
    };
    let (saved, password, environment) = args(Authentication::SavedPassword { name: &name });
    assert!(saved);
    assert_eq!(password[2..], ["-o", "NumberOfPasswordPrompts=1", "-o", "ConnectTimeout=10"]);
    assert!(!password.iter().any(|arg| arg.contains("BatchMode")), "{password:?}");
    // askpass 환경은 spawn이 붙인다. 계획 기본 환경은 askpass를 끈다.
    assert!(environment.contains(&("SSH_ASKPASS_REQUIRE".into(), Some("never".into()))));
    let (saved, key, _) = args(Authentication::Agent { public_key: KEY });
    assert!(!saved);
    assert_eq!(key[2..], ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
}

#[cfg(windows)]
#[test]
fn windows_listener_observation_requires_exact_address_and_owner() {
    for bind in ["127.0.0.1:0", "[::1]:0"] {
        let listener = TcpListener::bind(bind).unwrap();
        let address = listener.local_addr().unwrap();
        let pid = std::process::id();
        assert!(windows::owns_listener(address, pid).unwrap());
        assert!(!windows::owns_listener(address, 0).unwrap());
        let wildcard = if address.is_ipv4() { "0.0.0.0" } else { "::" };
        let wrong = (wildcard.parse::<std::net::IpAddr>().unwrap(), address.port()).into();
        assert!(!windows::owns_listener(wrong, pid).unwrap());
    }
}

#[cfg(target_os = "linux")]
mod loopback {
    use super::*;
    use crate::tunnels::tests::loopback::{Fixture, SERVER};
    use crate::tunnels::{Destination, State};
    use serde_json::json;
    use std::{io::{Read, Write}, net::{SocketAddr, TcpStream}, thread};

    const TIMEOUT: Duration = Duration::from_secs(4);

    fn free() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
    }

    impl Fixture {
        fn start(&self, tunnels: &mut Tunnels<SshChild>, owner: &Owner, route: Route) -> Start {
            let policy = match route {
                Route::SshLocal { .. } => SshServerPolicy::FixedLocal,
                Route::SshRemote { .. } => SshServerPolicy::ExactRemoteLoopback,
                Route::SshDynamic { .. } => SshServerPolicy::DestinationRestrictedSocks,
                _ => unreachable!(),
            };
            tunnels.begin_ssh(owner.clone(), self.directory.path(), route.clone(), &route, &self.ssh, policy, None).unwrap()
        }
    }

    fn attach(tunnels: &mut Tunnels<SshChild>, start: Start) -> TunnelId {
        let (id, result) = start.spawn();
        assert!(tunnels.finish_start(id, result).unwrap());
        id
    }

    fn wait(tunnels: &mut Tunnels<SshChild>, id: TunnelId, owner: &Owner) -> StateKind {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match tunnels.observe(id, owner).unwrap().state {
                State::Starting if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                State::Starting => panic!("터널 상태 확인 시간 초과"),
                State::Ready => return StateKind::Ready,
                State::Failed(end) => return StateKind::Failed(end.reason.clone()),
                State::Disconnected(_) => return StateKind::Disconnected,
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum StateKind { Ready, Failed(String), Disconnected }

    fn tcp(address: SocketAddr) -> TcpStream {
        let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        stream
    }

    fn answer(listener: &TcpListener, mut client: TcpStream, tag: &[u8; 4]) {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut service = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("전달 서비스 연결: {error}"),
            }
        };
        service.write_all(tag).unwrap();
        let mut received = [0; 4];
        client.read_exact(&mut received).unwrap();
        assert_eq!(&received, tag);
    }

    fn local(listen: SocketAddr, port: u16) -> Route {
        Route::SshLocal { server: SERVER.into(), listen, destination: Destination { host: "127.0.0.1".into(), port } }
    }

    fn remote(listen: SocketAddr, port: u16) -> Route {
        Route::SshRemote { server: SERVER.into(), listen, destination: Destination { host: "127.0.0.1".into(), port } }
    }

    #[test]
    #[ignore = "네트워크 없는 Ubuntu 컨테이너의 일회 키 SSH 서버 필요"]
    fn isolated_openssh_forwarding_and_tab_lifetime() {
        let fixture = Fixture::new();
        let mut tunnels = Tunnels::default();
        let a = tunnels.open_tab("window", "a").unwrap();
        let b = tunnels.open_tab("shared-window", "b").unwrap();
        let c = tunnels.open_tab("other-window", "c").unwrap();
        let d = tunnels.open_tab("other-window", "d").unwrap();
        let service = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = service.local_addr().unwrap().port();

        let listen_local = free();
        let start = fixture.start(&mut tunnels, &a, local(listen_local, port));
        let id = attach(&mut tunnels, start);
        assert_eq!(wait(&mut tunnels, id, &a), StateKind::Ready);
        let local_child = tunnels.entries[&id].transport.as_ref().unwrap().child.id();
        assert!(tunnels.share(id, &a, b.clone()));

        let listen_remote = free();
        let start = fixture.start(&mut tunnels, &c, remote(listen_remote, port));
        let other = attach(&mut tunnels, start);
        assert_eq!(wait(&mut tunnels, other, &c), StateKind::Ready);
        answer(&service, tcp(listen_remote), b"R01R");

        let listen_dynamic = free();
        let start = fixture.start(&mut tunnels, &d, Route::SshDynamic { server: SERVER.into(), listen: listen_dynamic });
        let socks = attach(&mut tunnels, start);
        assert_eq!(wait(&mut tunnels, socks, &d), StateKind::Ready);
        let mut stream = tcp(listen_dynamic);
        stream.write_all(&[5, 1, 0]).unwrap();
        let mut method = [0; 2];
        stream.read_exact(&mut method).unwrap();
        assert_eq!(method, [5, 0]);
        let [hi, lo] = port.to_be_bytes();
        stream.write_all(&[5, 1, 0, 1, 127, 0, 0, 1, hi, lo]).unwrap();
        let mut reply = [0; 10];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply[..4], &[5, 0, 0, 1]);
        answer(&service, stream, b"R01D");

        let external = TcpListener::bind("127.0.0.1:0").unwrap();
        let external_address = external.local_addr().unwrap();
        let child = tunnels.entries.get_mut(&id).unwrap().transport.as_mut().unwrap();
        assert!(child.open_stream(external_address).is_err());
        // 소유권 검사용 소켓은 보류 큐에서 꺼내고 새 연결로 외부 서비스 응답을 확인한다.
        drop(external.accept().unwrap());
        assert!(tunnels.close_window("window").is_empty());
        let stream = tunnels.entries.get_mut(&id).unwrap().transport.as_mut().unwrap().open_stream(listen_local).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        answer(&service, stream, b"R01L");
        assert!(tunnels.close_window("shared-window").is_empty());
        assert!(!Path::new(&format!("/proc/{local_child}")).exists(), "SSH 자식이 회수되지 않았습니다");
        assert!(TcpStream::connect_timeout(&listen_local, TIMEOUT).is_err());
        answer(&service, tcp(listen_remote), b"R01C");
        answer(&external, tcp(external_address), b"LIVE");

        tunnels.entries.get_mut(&socks).unwrap().transport.as_mut().unwrap().child.kill().unwrap();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if wait(&mut tunnels, socks, &d) == StateKind::Disconnected { break; }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(tunnels.observe(socks, &c).is_none());
        answer(&service, tcp(listen_remote), b"R01X");
        assert!(tunnels.close_tab(&c).is_empty());
        let deadline = Instant::now() + TIMEOUT;
        while TcpStream::connect_timeout(&listen_remote, TIMEOUT).is_ok() {
            assert!(Instant::now() < deadline, "원격 수신이 닫히지 않았습니다");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "네트워크 없는 Ubuntu 컨테이너의 일회 키 SSH 서버 필요"]
    fn isolated_openssh_bind_races_and_late_close() {
        let fixture = Fixture::new();
        let mut tunnels = Tunnels::default();
        let owner = tunnels.open_tab("window", "tab").unwrap();
        for remote_side in [false, true] {
            let listener = free();
            let policy = SshServerPolicy::FixedLocal;
            let proposed = local(listener, 9);
            let different = local(listener, 10);
            assert!(tunnels.begin_ssh(owner.clone(), fixture.directory.path(), proposed.clone(), &different, &fixture.ssh, policy, None).is_err());
            let mut changed = serde_json::to_value(&fixture.ssh.1).unwrap();
            changed["port"] = json!(1);
            let changed = (fixture.ssh.0, serde_json::from_value(changed).unwrap());
            assert!(tunnels.begin_ssh(owner.clone(), fixture.directory.path(), proposed.clone(), &proposed, &changed, policy, None).is_err());
            let stale = (std::num::NonZeroU64::new(2).unwrap(), serde_json::from_value(serde_json::to_value(&fixture.ssh.1).unwrap()).unwrap());
            assert!(tunnels.begin_ssh(owner.clone(), fixture.directory.path(), proposed.clone(), &proposed, &stale, policy, None).is_err());
            let route = if remote_side { remote(listener, 9) } else { local(listener, 9) };
            let start = fixture.start(&mut tunnels, &owner, route);
            let (id, result) = start.spawn();
            // 새 자식은 제어 요청 전에는 포트를 열지 않는다.
            let existing = TcpListener::bind(listener).unwrap();
            assert!(tunnels.finish_start(id, result).unwrap());
            match wait(&mut tunnels, id, &owner) {
                StateKind::Failed(message) => assert!(message.contains(&listener.to_string()), "{message}"),
                state => panic!("충돌 결과: {state:?}"),
            }
            answer(&existing, tcp(listener), b"LIVE");
        }
        let listen = free();
        let old = fixture.start(&mut tunnels, &owner, local(listen, 9));
        assert!(tunnels.close_tab(&owner).is_empty());
        let reopened = tunnels.open_tab("window", "tab").unwrap();
        let start = fixture.start(&mut tunnels, &reopened, local(listen, 9));
        let id = attach(&mut tunnels, start);
        assert_eq!(wait(&mut tunnels, id, &reopened), StateKind::Ready);
        let (old_id, result) = old.spawn();
        assert!(!tunnels.finish_start(old_id, result).unwrap());
        assert!(tunnels.close_tab(&owner).is_empty());
        assert_eq!(wait(&mut tunnels, id, &reopened), StateKind::Ready);
    }
}

/// 전달 자식을 닫으면 ssh 자식이 먼저 멈추고 그 뒤에 접속 계획의 SSM 전달이 닫힌다.
#[test]
fn closing_stops_the_ssh_child_before_the_forward() {
    use crate::ssh::{ApprovedHost, Authentication, Endpoint, Transport, TrustStore};
    use std::sync::{Arc, Mutex};
    use crate::tunnels::{Destination, Observation, Transport as _};
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
    const SHA: &str = "SHA256:UCUiLr7Pjs9wFFJMDByLgc3NrtdU344OgUM45wZPcIQ";

    /// 닫힐 때 ssh 자식 역할 프로세스가 아직 수신 중인지 기록한다.
    struct Probe { child: SocketAddr, seen: Arc<Mutex<Vec<&'static str>>> }
    impl crate::tunnels::Transport for Probe {
        fn observe(&mut self) -> Observation { Observation::Listening }
        fn close(&mut self) -> io::Result<()> { Ok(()) }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let alive = TcpStream::connect_timeout(&self.child, Duration::from_millis(500)).is_ok();
            self.seen.lock().unwrap().push(if alive { "전달 닫힘(ssh 실행 중)" } else { "전달 닫힘" });
        }
    }

    // ssh 자식 역할: 가짜 CLI 픽스처의 수신 모드다. 종료되면 연결이 거부된다.
    let child_address = crate::tunnels::ssm::tests::bind_loopback().local_addr().unwrap();
    let port = child_address.port().to_string();
    let mut command = Command::new(crate::tunnels::ssm::tests::fixture_program());
    command.args(["plugin", &port, "fixture-session", &port]);
    silent(&mut command);
    let child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect_timeout(&child_address, Duration::from_millis(200)).is_err() {
        assert!(Instant::now() < deadline, "ssh 자식 역할 프로세스가 수신하지 않습니다");
        std::thread::sleep(Duration::from_millis(20));
    }

    let root = tempfile::tempdir().unwrap();
    let store = TrustStore::create(&root.path().join(crate::ssh::TRUST_DIRECTORY)).unwrap();
    let endpoint = Endpoint::new("dev.example.test", 2222).unwrap();
    let approved = ApprovedHost::confirm(&endpoint, &endpoint, SHA).unwrap();
    store.register(&approved, KEY).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let forward = Box::new(Probe { child: child_address, seen: seen.clone() });
    let connection = Arc::new(ConnectionPlan::prepare(&store, &approved, "deploy",
        Transport::Ssm { port: 40022, forward }, Authentication::Agent { public_key: KEY }).unwrap());
    let route = Route::SshLocal { server: "ssh-server".into(), listen: SocketAddr::from(([127, 0, 0, 1], 15441)),
        destination: Destination { host: "127.0.0.1".into(), port: 5432 } };
    let plan = SshPlan::new(&route, &route, SshServerPolicy::FixedLocal).unwrap();
    let mut configured = Command::new(crate::tunnels::ssm::tests::fixture_program());
    let readiness = Readiness::configure(&mut configured, crate::tunnels::ssm::tests::fixture_program(), &plan).unwrap();
    let forward = SshChild {
        child, readiness, plan, deadline: Instant::now(), ready: false,
        #[cfg(any(windows, target_os = "linux"))]
        _exchange: None,
        _connection: connection,
    };
    drop(forward);
    assert_eq!(*seen.lock().unwrap(), ["전달 닫힘"]);
}
