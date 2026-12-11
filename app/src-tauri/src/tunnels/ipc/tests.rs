use std::{cell::Cell, io};

use super::super::{Observation, Transport};
use super::*;
use crate::{connections::with_saved_ssh, tunnels::ssh::SavedSsh};
use serde_json::json;

struct Probe<'a> { signal: Observation, closes: &'a Cell<usize>, close_failures: usize }

impl Transport for Probe<'_> {
    fn observe(&mut self) -> Observation { std::mem::replace(&mut self.signal, Observation::Pending) }
    fn close(&mut self) -> io::Result<()> {
        let attempts = self.closes.get() + 1;
        self.closes.set(attempts);
        if attempts <= self.close_failures { return Err(io::Error::other(format!("close failed {attempts}"))); }
        Ok(())
    }
}

#[test]
fn tunnels_ipc_rejects_raw_destinations_and_unsupported_transports() {
    let forged = json!({"tab":"x", "request":{"direction":"dynamic","listen":1080,"command":"ssh"}});
    assert!(serde_json::from_value::<Start>(forged).is_err());
    let remote_vnc = PortRequest::Local { listen: 5901, host: "other.example".into(), port: 5900, protocol: Some(Protocol::Vnc) };
    assert!(remote_vnc.ssh("saved".into()).unwrap_err().contains("루프백"));
    let ssm = PortRequest::Ssm { listen: 3391, port: 3389, host: None, protocol: None };
    assert!(ssm.ssh("saved".into()).unwrap_err().contains("SSM 경로"));
    #[cfg(windows)]
    assert!(PortRequest::Remote { listen: 3391, host: "127.0.0.1".into(), port: 3389 }
        .ssh("saved".into()).unwrap_err().contains("Windows OpenSSH"));
}

#[test]
fn unsupported_ssm_stops_before_approval_or_process_creation() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let request = || PortRequest::Ssm { listen: 3391, port: 3389, host: None, protocol: None };
    let result = tabs.start(0, dir.path(), "unused", request(), |_| panic!("SSM 승인 창을 열었습니다"));
    assert_eq!(result.unwrap_err(), STALE);
    // SSH 대상 탭에서는 SSM 전달을 승인하거나 실행하지 않는다.
    let draft = serde_json::from_value::<crate::connections::profile::Draft>(crate::connections::tests::ssh_draft(dir.path()))
        .unwrap().validate().unwrap();
    crate::connections::save_test_profile(dir.path(), draft);
    let handle = tabs.open(0, dir.path(), "ssh-server".into(), "SSH 탭".into()).unwrap();
    let result = tabs.start(0, dir.path(), &handle, request(), |_| panic!("SSM 승인 창을 열었습니다"));
    assert_eq!(result.unwrap_err(), "저장된 SSM 대상이 필요합니다");
    assert!(tabs.document(0).unwrap().entries.is_empty());
}

#[test]
fn cancelled_or_stale_native_approval_does_not_start_a_tunnel() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let target = "ssh-server";
    let mut profile = crate::connections::tests::ssh_draft(dir.path());
    profile["target"]["ssh"]["auth"] = json!({"kind":"keyFile", "privateKeyPath": dir.path().join("client")});
    // 지문을 입력하지 않은 세션은 승인 창에 등록된 핀의 지문을 보여 준다.
    profile["target"]["ssh"].as_object_mut().unwrap().remove("hostKeyFingerprint");
    let draft = serde_json::from_value::<crate::connections::profile::Draft>(profile).unwrap().validate().unwrap();
    crate::connections::save_test_profile(dir.path(), draft);
    let handle = tabs.open(0, dir.path(), target.into(), "시험 터널".into()).unwrap();
    // 확인 창이 없는 터널 시작은 핀이 없으면 승인 창 전에 중단한다.
    assert_eq!(tabs.start(0, dir.path(), &handle, PortRequest::Dynamic { listen: 1080 }, |_| panic!("핀 없이 승인 창을 열었습니다")),
        Err("호스트 키 확인 필요".into()));
    {
        use crate::ssh::{ApprovedHost, Endpoint, TRUST_DIRECTORY, TrustStore};
        const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
        const SHA: &str = "SHA256:UCUiLr7Pjs9wFFJMDByLgc3NrtdU344OgUM45wZPcIQ";
        let endpoint = Endpoint::new("dev.example.test", 2222).unwrap();
        TrustStore::create(&dir.path().join(TRUST_DIRECTORY)).unwrap()
            .register(&ApprovedHost::confirm(&endpoint, &endpoint, SHA).unwrap(), KEY).unwrap();
    }
    #[cfg(windows)]
    {
        let remote = tabs.start(0, dir.path(), &handle, PortRequest::Remote {
            listen: 3391,
            host: "127.0.0.1".into(),
            port: 3389,
        }, |_| panic!("Windows 원격 전달 승인 창을 열었습니다"));
        assert!(remote.unwrap_err().contains("Windows OpenSSH"));
        assert!(tabs.snapshot(0, &handle).unwrap().is_empty());
    }

    let request = || PortRequest::Dynamic { listen: 1080 };

    let cancelled = tabs.start(0, dir.path(), &handle, request(), |description| {
        assert!(description.contains("deploy@dev.example.test:2222"));
        assert!(description.contains("SHA256:UCUiLr7Pjs9wFFJMDByLgc3NrtdU344OgUM45wZPcIQ"));
        assert!(description.contains("-D 127.0.0.1:1080 → SOCKS"));
        assert!(description.contains("PermitOpen"));
        assert_eq!(tabs.confirm_desktop_cleanup(0, "close", &CancellationToken::new()).unwrap_err(), APPROVAL_PENDING);
        let doc = tabs.document(0).unwrap();
        assert!(doc.approving);
        assert!(doc.close_request.is_none());
        Ok(false)
    });
    assert_eq!(cancelled.unwrap(), None);
    assert!(tabs.snapshot(0, &handle).unwrap().is_empty());
    assert!(!tabs.document(0).unwrap().approving);

    let stale = tabs.start(0, dir.path(), &handle, request(), |_| {
        tabs.navigate(false);
        Ok(true)
    });
    assert_eq!(stale.unwrap_err(), STALE);
    assert!(tabs.document(1).unwrap().entries.is_empty());
}

#[test]
fn desktop_rejects_protocol_mismatch_and_changed_saved_ssh_before_connecting() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let target = "ssh-server";
    let mut profile = crate::connections::tests::ssh_draft(dir.path());
    let key = |name| json!({"kind":"keyFile", "privateKeyPath": dir.path().join(name)});
    let save = |profile| {
        let draft = serde_json::from_value::<crate::connections::profile::Draft>(profile).unwrap().validate().unwrap();
        crate::connections::save_test_profile(dir.path(), draft);
    };
    profile["target"]["ssh"]["auth"] = key("original");
    save(profile.clone());
    let original = with_saved_ssh(dir.path(), target, |saved| saved.unwrap()).unwrap();
    let epoch = tabs.epoch();
    let handle = tabs.open(epoch, dir.path(), target.into(), "시험 터널".into()).unwrap();
    let destination = Destination { host: "127.0.0.1".into(), port: 3389 };
    let route = Route::SshLocal { server: target.into(), listen: ([127, 0, 0, 1], 3390).into(), destination: destination.clone() };
    let id = {
        let mut doc = tabs.document(epoch).unwrap();
        let owner = doc.tabs[&handle].owner.clone();
        let id = doc.tunnels.begin(owner, route).unwrap();
        doc.tabs.get_mut(&handle).unwrap().ids.push(id);
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: Some(Protocol::Rdp) });
        id.0.to_string()
    };
    let outsider = tabs.open(epoch, dir.path(), target.into(), "별도 탭".into()).unwrap();
    assert_eq!(tabs.open_desktop(epoch, dir.path(), (&outsider, &id), target, &destination, Protocol::Rdp, (original.0, &original.1))
        .err().unwrap(), "이 탭이 소유한 터널이 아닙니다");
    let issue = |handle: &str, protocol, approved: &SavedSsh| tabs.open_desktop(
        epoch, dir.path(), (handle, &id), target, &destination, protocol, (approved.0, &approved.1),
    );
    assert_eq!(issue(&handle, Protocol::Vnc, &original).err().unwrap(), "승인된 터널 서비스가 일치하지 않습니다");
    assert_eq!(issue(&handle, Protocol::Rdp, &original).err().unwrap(), "터널 수신이 준비되지 않았습니다");

    profile["targetRevision"] = json!(1);
    profile["target"]["ssh"]["auth"] = key("replacement");
    save(profile.clone());
    let replacement = with_saved_ssh(dir.path(), target, |saved| saved.unwrap()).unwrap();
    assert_eq!(issue(&handle, Protocol::Rdp, &original).err().unwrap(), "승인된 SSH 접속 설정이 변경되었습니다");
    profile["targetRevision"] = json!(2);
    profile["target"]["ssh"]["auth"] = key("original");
    save(profile);
    assert_eq!(issue(&handle, Protocol::Rdp, &original).err().unwrap(), "승인된 SSH 접속 설정이 변경되었습니다");

    let restored = with_saved_ssh(dir.path(), target, |saved| saved.unwrap()).unwrap();
    assert_eq!(restored.1, original.1);
    assert_ne!(restored.0, original.0);
    let reopened = tabs.open(epoch, dir.path(), target.into(), "원복 후 터널".into()).unwrap();
    let reopened_id = {
        let mut doc = tabs.document(epoch).unwrap();
        let owner = doc.tabs[&reopened].owner.clone();
        let route = doc.tunnels.entries[&TunnelId(id.parse().unwrap())].route.clone();
        let id = doc.tunnels.begin(owner, route).unwrap();
        doc.tabs.get_mut(&reopened).unwrap().ids.push(id);
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: Some(Protocol::Rdp) });
        id.0.to_string()
    };
    let issue_reopened = |approved: &SavedSsh| tabs.open_desktop(epoch, dir.path(), (&reopened, &reopened_id),
        target, &destination, Protocol::Rdp, (approved.0, &approved.1));
    let different_ssh = (restored.0, replacement.1);
    assert_eq!(issue_reopened(&original).err().unwrap(), "승인된 SSH 접속 설정이 변경되었습니다");
    assert_eq!(issue_reopened(&different_ssh).err().unwrap(), "승인된 SSH 접속 설정이 변경되었습니다");
    assert_eq!(issue_reopened(&restored).err().unwrap(), "터널 수신이 준비되지 않았습니다");

    tabs.navigate(false);
    assert_eq!(issue(&handle, Protocol::Rdp, &original).err().unwrap(), STALE);
}

#[test]
fn desktop_requires_exact_same_host_loopback_destination() {
    let listen = ([127, 0, 0, 1], 3390).into();
    for (host, allowed) in [("127.0.0.1", true), ("::1", true), ("127.0.0.2", false), ("localhost", false)] {
        let destination = Destination { host: host.into(), port: 3389 };
        let route = Route::SshLocal { server: "ssh-server".into(), listen, destination: destination.clone() };
        assert_eq!(desktop_listener(&route, "ssh-server", &destination).is_ok(), allowed);
        assert!(desktop_listener(&route, "other-server", &destination).is_err());
        assert!(desktop_listener(&route, "ssh-server", &Destination { port: 5900, ..destination }).is_err());
    }
}

#[test]
fn desktop_route_survives_source_close_and_cleans_up_on_last_owner() {
    for end in ["release", "child exit", "navigation"] {
        let closes = Cell::new(0);
        let mut tunnels = Tunnels::default();
        let source = tunnels.open_tab("0", "source").unwrap();
        let id = tunnels.begin(source.clone(), Route::SshLocal {
            server: "ssh-server".into(), listen: ([127, 0, 0, 1], 3390).into(),
            destination: Destination { host: "127.0.0.1".into(), port: 3389 },
        }).unwrap();
        tunnels.finish_start(id, Ok(Probe { signal: Observation::Listening, closes: &closes, close_failures: 0 })).unwrap();
        assert!(matches!(tunnels.observe(id, &source).unwrap().state, State::Ready));
        let owner = tunnels.retain_desktop(id, &source).unwrap();
        let other_desktop = tunnels.retain_desktop(id, &source).unwrap();
        let loss = tunnels.entries.get_mut(&id).unwrap().desktop_loss.get_or_insert_with(CancellationToken::new).child_token();
        assert!(tunnels.close_tab(&source).is_empty());
        assert_eq!(closes.get(), 0);
        assert!(tunnels.entries[&id].transport.is_some());
        assert!(!loss.is_cancelled());
        assert!(tunnels.release(id, &other_desktop).unwrap());
        assert_eq!(closes.get(), 0);
        assert!(!loss.is_cancelled());
        match end {
            "navigation" => {
                tunnels.revoke_desktops();
                assert!(loss.is_cancelled());
                assert!(tunnels.close_window("0").is_empty());
            }
            "child exit" => {
                tunnels.entries.get_mut(&id).unwrap().transport.as_mut().unwrap().signal = Observation::Ended("exited".into());
                assert!(matches!(tunnels.observe_route(id).unwrap().state, State::Disconnected(_)));
                assert!(loss.is_cancelled());
                assert!(tunnels.release(id, &owner).unwrap());
            }
            _ => assert!(tunnels.release(id, &owner).unwrap()),
        }
        assert!(loss.is_cancelled());
        assert!(!tunnels.entries.contains_key(&id));
        assert_eq!(closes.get(), 1);
    }
}

#[test]
fn last_desktop_release_reports_active_or_observed_child_failure_and_retries_only_that_child() {
    for observed in [false, true] {
        let closes = Cell::new(0);
        let unrelated_closes = Cell::new(0);
        let mut tunnels = Tunnels::default();
        let source = tunnels.open_tab("0", "source").unwrap();
        let route = Route::SshLocal { server: "saved".into(), listen: ([127, 0, 0, 1], 3390).into(),
            destination: Destination { host: "127.0.0.1".into(), port: 3389 } };
        let id = tunnels.begin(source.clone(), route.clone()).unwrap();
        tunnels.finish_start(id, Ok(Probe { signal: Observation::Listening, closes: &closes, close_failures: 2 })).unwrap();
        assert!(matches!(tunnels.observe(id, &source).unwrap().state, State::Ready));
        let owner = tunnels.retain_desktop(id, &source).unwrap();
        let other_desktop = tunnels.retain_desktop(id, &source).unwrap();
        let loss = tunnels.entries.get_mut(&id).unwrap().desktop_loss.get_or_insert_with(CancellationToken::new).child_token();

        let unrelated = tunnels.open_tab("0", "unrelated").unwrap();
        let other_id = tunnels.begin(unrelated, route).unwrap();
        tunnels.finish_start(other_id, Ok(Probe { signal: Observation::Listening, closes: &unrelated_closes, close_failures: 0 })).unwrap();
        assert!(tunnels.close_tab(&source).is_empty());
        if observed {
            tunnels.entries.get_mut(&id).unwrap().transport.as_mut().unwrap().signal = Observation::Ended("exit unconfirmed".into());
            assert!(matches!(tunnels.observe_route(id).unwrap().state, State::Disconnected(_)));
        }
        assert!(tunnels.release(id, &other_desktop).unwrap());
        assert_eq!(closes.get(), usize::from(observed));
        assert_eq!(tunnels.release(id, &owner).unwrap_err().to_string(), "close failed 1");
        assert!(loss.is_cancelled());
        assert!(!tunnels.entries.contains_key(&id));
        assert_eq!(tunnels.desktop_cleanup_error(id, "0"), Some("close failed 1"));
        assert!(tunnels.confirm_desktop_cleanup("1", |_| panic!("다른 문서 전달 철회")).is_ok());
        tunnels.retry_desktop_cleanup(id, "1").unwrap();
        tunnels.retry_desktop_cleanup(other_id, "0").unwrap();
        assert_eq!(closes.get(), 1);
        assert_eq!(tunnels.retry_desktop_cleanup(id, "0").unwrap_err().to_string(), "close failed 2");
        assert_eq!(tunnels.desktop_cleanup_error(id, "0"), Some("close failed 2"));
        tunnels.retry_desktop_cleanup(id, "0").unwrap();
        tunnels.retry_desktop_cleanup(id, "0").unwrap();
        assert_eq!(tunnels.desktop_cleanup_error(id, "0"), None);
        assert_eq!(closes.get(), 3);
        assert_eq!(unrelated_closes.get(), 0);
    }
}

#[test]
fn same_document_hard_close_reports_new_failure_and_retries_only_desktop_owned_children() {
    let closes = Cell::new(0);
    let shared_closes = Cell::new(0);
    let other_document_closes = Cell::new(0);
    let detached_closes = Cell::new(0);
    let mut tunnels = Tunnels::default();
    fn issue<'a>(tunnels: &mut Tunnels<Probe<'a>>, window: &str, name: &str, closes: &'a Cell<usize>,
                 close_failures: usize, source_open: bool) -> (TunnelId, Owner, CancellationToken) {
        let source = tunnels.open_tab(window, name).unwrap();
        let id = tunnels.begin(source.clone(), Route::SshLocal {
            server: "saved".into(), listen: ([127, 0, 0, 1], 3390).into(),
            destination: Destination { host: "127.0.0.1".into(), port: 3389 },
        }).unwrap();
        tunnels.finish_start(id, Ok(Probe { signal: Observation::Listening, closes, close_failures })).unwrap();
        assert!(matches!(tunnels.observe(id, &source).unwrap().state, State::Ready));
        let owner = tunnels.retain_desktop(id, &source).unwrap();
        let loss = tunnels.entries.get_mut(&id).unwrap().desktop_loss.get_or_insert_with(CancellationToken::new).child_token();
        if !source_open { assert!(tunnels.close_tab(&source).is_empty()); }
        (id, owner, loss)
    }
    let (id, owner, loss) = issue(&mut tunnels, "0", "source", &closes, 1, false);
    let (_, _, shared_loss) = issue(&mut tunnels, "0", "shared", &shared_closes, 0, true);
    let (_, _, other_loss) = issue(&mut tunnels, "1", "other", &other_document_closes, 0, false);

    let detached_source = tunnels.open_tab("0", "detached").unwrap();
    let detached_id = tunnels.begin(detached_source.clone(), Route::SshLocal {
        server: "saved".into(), listen: ([127, 0, 0, 1], 3391).into(),
        destination: Destination { host: "127.0.0.1".into(), port: 3389 },
    }).unwrap();
    tunnels.finish_start(detached_id, Ok(Probe { signal: Observation::Listening, closes: &detached_closes, close_failures: 1 })).unwrap();
    assert_eq!(tunnels.close_tab(&detached_source).len(), 1);

    assert_eq!(tunnels.confirm_desktop_cleanup("0", |removed| assert_eq!(removed, id)).unwrap_err().to_string(), "close failed 1");
    assert_eq!(closes.get(), 1);
    assert!(loss.is_cancelled());
    assert!(!tunnels.release(id, &owner).unwrap());
    assert_eq!(tunnels.desktop_cleanup_error(id, "0"), Some("close failed 1"));
    assert!(tunnels.confirm_desktop_cleanup("0", |_| panic!("이미 철회한 전달")).is_ok());
    assert_eq!(closes.get(), 2);
    assert_eq!(tunnels.desktop_cleanup_error(id, "0"), None);
    assert_eq!(shared_closes.get(), 0);
    assert_eq!(other_document_closes.get(), 0);
    assert!(!shared_loss.is_cancelled());
    assert!(!other_loss.is_cancelled());
    assert_eq!(detached_closes.get(), 1);
}

pub(crate) fn rdp_test_lease() -> (TunnelTabs, DesktopLease) {
    test_lease(Protocol::Rdp)
}

fn test_lease(protocol: Protocol) -> (TunnelTabs, DesktopLease) {
    let dir = tempfile::tempdir().unwrap();
    test_lease_at(dir.path(), protocol)
}

fn test_lease_at(directory: &Path, protocol: Protocol) -> (TunnelTabs, DesktopLease) {
    let tabs = TunnelTabs::default();
    let target = "ssh-server";
    let profile = crate::connections::tests::ssh_draft(directory);
    let draft = serde_json::from_value::<crate::connections::profile::Draft>(profile).unwrap().validate().unwrap();
    crate::connections::save_test_profile(directory, draft);
    let handle = tabs.open(0, directory, target.into(), "시험 터널".into()).unwrap();
    let destination = Destination { host: "127.0.0.1".into(), port: 5900 };
    let lease = {
        let mut doc = tabs.document(0).unwrap();
        let source = doc.tabs[&handle].owner.clone();
        let route = doc.tabs[&handle].saved.clone();
        let id = doc.tunnels.begin(source.clone(), Route::SshLocal {
            server: target.into(), listen: ([127, 0, 0, 1], 5901).into(), destination: destination.clone(),
        }).unwrap();
        let tunnel = doc.tunnels.entries.get_mut(&id).unwrap();
        tunnel.state = State::Ready;
        let loss = tunnel.desktop_loss.get_or_insert_with(CancellationToken::new).child_token();
        let owner = doc.tunnels.retain_desktop(id, &source).unwrap();
        DesktopLease { document: Arc::downgrade(&tabs.0), epoch: 0, id, owner: Some(owner), target: target.into(), route,
            destination, protocol, stream: None, loss }
    };
    (tabs, lease)
}

#[test]
fn desktop_preflight_rejects_closed_source_and_failed_cleanup_records() {
    let (tabs, lease) = test_lease(Protocol::Rdp);
    let id = lease.id;
    let source = tabs.document(0).unwrap().tabs.keys().next().unwrap().clone();
    let selector = id.0.to_string();
    let preflight = || tabs.preflight_desktop(0, (&source, &selector), lease.target(), lease.destination(), Protocol::Rdp);
    let owner = {
        let mut doc = tabs.document(0).unwrap();
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: Some(Protocol::Rdp) });
        let tab = doc.tabs.get_mut(&source).unwrap();
        tab.ids.push(id);
        tab.owner.clone()
    };
    assert_eq!(lease.while_live(|| 7), Some(7));
    {
        let mut doc = tabs.document(0).unwrap();
        assert!(doc.tunnels.entries.get_mut(&id).unwrap().owners.remove(&owner));
    }
    assert_eq!(preflight().unwrap_err(), "이 탭이 소유한 터널이 아닙니다");
    {
        let mut doc = tabs.document(0).unwrap();
        doc.tunnels.entries.get_mut(&id).unwrap().owners.insert(owner.clone());
        inject_desktop_cleanup_failure(&mut doc, id);
    }
    assert_eq!(preflight().unwrap_err(), "터널 수신이 준비되지 않았습니다");
    {
        let mut doc = tabs.document(0).unwrap();
        assert!(doc.tunnels.cleanup.contains_key(&id));
        assert!(doc.tunnels.close_tab(&owner).is_empty());
        assert!(doc.tabs.contains_key(&source));
        assert!(doc.entries.contains_key(&id));
    }
    assert_eq!(preflight().unwrap_err(), STALE);
    tabs.close(0, &source).unwrap();
    assert_eq!(preflight().unwrap_err(), STALE);
}

#[test]
fn desktop_live_gate_rejects_removed_owner_and_retired_document() {
    let (tabs, lease) = test_lease(Protocol::Vnc);
    assert_eq!(lease.while_live(|| 7), Some(7));
    {
        let mut doc = tabs.document(0).unwrap();
        let tunnel = doc.tunnels.entries.get_mut(&lease.id).unwrap();
        assert!(tunnel.owners.remove(lease.owner.as_ref().unwrap()));
    }
    assert!(!lease.loss.is_cancelled());
    assert_eq!(lease.while_live(|| panic!("소유권 해제 후 쓰기")), None::<()>);
    tabs.navigate(false);
    assert_eq!(lease.while_live(|| panic!("문서 이동 후 쓰기")), None::<()>);
}

#[test]
fn cleanup_ticket_and_hard_close_reject_retired_document() {
    let (tabs, lease) = test_lease(Protocol::Rdp);
    let source = tabs.document(0).unwrap().tabs.keys().next().unwrap().clone();
    tabs.close(0, &source).unwrap();
    inject_desktop_cleanup_failure(&mut tabs.document(0).unwrap(), lease.id);
    let mut error = lease.release().unwrap_err();
    let revoked = CancellationToken::new();
    tabs.confirm_desktop_cleanup(0, "old", &revoked).unwrap();
    revoked.cancel();
    assert_eq!(tabs.close(0, &source).unwrap_err(), CLOSING);
    tabs.navigate(false);
    assert_eq!(error.retry().unwrap_err(), STALE);
    let current = CancellationToken::new();
    assert_eq!(tabs.confirm_desktop_cleanup(0, "old", &current).unwrap_err(), EXPIRED);
    tabs.confirm_desktop_cleanup(1, "new", &current).unwrap();
    tabs.release_desktop_close_gate(0, "new");
    tabs.release_desktop_close_gate(1, "old");
    assert_eq!(tabs.close(1, &source).unwrap_err(), CLOSING);
    tabs.release_desktop_close_gate(1, "new");
    tabs.close(1, &source).unwrap();
}

fn inject_desktop_cleanup_failure(doc: &mut Document, id: TunnelId) {
    assert!(doc.tunnels.entries[&id].transport.is_none());
    let window = doc.tunnels.entries[&id].owners.iter().next().unwrap().window.clone();
    doc.tunnels.cleanup.insert(id, super::super::Cleanup {
        transports: Vec::new(),
        observed_windows: [window].into(),
        desktop: None,
    });
    doc.tunnels.entries.get_mut(&id).unwrap().state = State::Disconnected(super::super::End {
        reason: "시험 전달 종료".into(), cleanup_error: Some(io::Error::other("close failed")),
    });
}

#[test]
fn explicit_release_returns_a_ticket_and_drop_keeps_pending_cleanup_visible() {
    for release in [true, false] {
        let (tabs, lease) = test_lease(Protocol::Rdp);
        let id = lease.id;
        let loss = lease.loss();
        let source = tabs.document(0).unwrap().tabs.keys().next().unwrap().clone();
        tabs.close(0, &source).unwrap();
        inject_desktop_cleanup_failure(&mut tabs.document(0).unwrap(), id);

        if release {
            let mut error = lease.release().unwrap_err();
            assert_eq!(error.to_string(), "SSH 터널 종료 확인 불가: close failed");
            assert_eq!(tabs.document(0).unwrap().tunnels.desktop_cleanup_error(id, "0"), Some("close failed"));
            error.retry().unwrap();
            error.retry().unwrap();
        } else {
            drop(lease);
            assert_eq!(tabs.document(0).unwrap().tunnels.desktop_cleanup_error(id, "0"), Some("close failed"));
            let revoked = CancellationToken::new();
            tabs.confirm_desktop_cleanup(0, "close", &revoked).unwrap();
        }
        assert!(loss.is_cancelled());
        assert_eq!(tabs.document(0).unwrap().tunnels.desktop_cleanup_error(id, "0"), None);
    }
}

#[test]
fn cancelled_or_pending_close_preserves_the_desktop_only_lease() {
    let (tabs, lease) = test_lease(Protocol::Rdp);
    let loss = lease.loss();
    let revoked = CancellationToken::new();
    let source = tabs.document(0).unwrap().tabs.keys().next().unwrap().clone();
    tabs.close(0, &source).unwrap();
    revoked.cancel();
    assert_eq!(tabs.confirm_desktop_cleanup(0, "expired", &revoked).unwrap_err(), EXPIRED);
    assert_eq!(lease.while_live(|| 7), Some(7));
    assert!(tabs.document(0).unwrap().close_request.is_none());
    tabs.document(0).unwrap().approving = true;
    assert_eq!(tabs.confirm_desktop_cleanup(0, "waiting", &CancellationToken::new()).unwrap_err(), APPROVAL_PENDING);
    assert_eq!(lease.while_live(|| 7), Some(7));
    assert!({
        let doc = tabs.document(0).unwrap();
        doc.approving && doc.close_request.is_none()
    });
    tabs.document(0).unwrap().approving = false;
    tabs.confirm_desktop_cleanup(0, "current", &CancellationToken::new()).unwrap();
    assert!(loss.is_cancelled());
    assert_eq!(lease.while_live(|| 7), None);
    assert!(lease.release().is_ok());
}

#[test]
fn confirmed_close_blocks_mutations_but_not_status_or_shared_desktop_release() {
    let dir = tempfile::tempdir().unwrap();
    let (tabs, lease) = test_lease_at(dir.path(), Protocol::Vnc);
    let id = lease.id;
    let selector = id.0.to_string();
    let source = {
        let mut doc = tabs.document(0).unwrap();
        let source = doc.tabs.keys().next().unwrap().clone();
        doc.tabs.get_mut(&source).unwrap().ids.push(id);
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: Some(Protocol::Vnc) });
        source
    };
    let target = lease.target();
    let recipient = tabs.open(0, dir.path(), target.into(), "공유받는 탭".into()).unwrap();
    let revoked = CancellationToken::new();
    tabs.confirm_desktop_cleanup(0, "close", &revoked).unwrap();
    assert_eq!(tabs.confirm_desktop_cleanup(0, "competing", &revoked).unwrap_err(), CLOSING);
    assert_eq!(tabs.open(0, dir.path(), target.into(), "새 터널".into()).unwrap_err(), CLOSING);
    assert_eq!(tabs.share(0, &source, &recipient, id).unwrap_err(), CLOSING);
    assert_eq!(tabs.close(0, &source).unwrap_err(), CLOSING);
    assert_eq!(tabs.start(0, dir.path(), &source, PortRequest::Dynamic { listen: 1080 },
        |_| panic!("창을 닫는 중에 SSH 승인을 요청했습니다")).unwrap_err(), CLOSING);
    assert_eq!(tabs.preflight_desktop(0, (&source, &selector), target, lease.destination(), Protocol::Vnc).unwrap_err(), CLOSING);
    assert_eq!(tabs.open_desktop(0, dir.path(), (&source, &selector), target, lease.destination(), Protocol::Vnc,
        lease.approval()).err().unwrap(), CLOSING);

    assert_eq!(tabs.snapshot(0, &source).unwrap().len(), 1);
    assert_eq!(lease.while_live(|| 7), Some(7));
    lease.release().unwrap();
    assert_eq!(tabs.snapshot(0, &source).unwrap().len(), 1);
    tabs.release_desktop_close_gate(0, "competing");
    assert_eq!(tabs.close(0, &source).unwrap_err(), CLOSING);
    tabs.release_desktop_close_gate(0, "close");
    tabs.share(0, &source, &recipient, id).unwrap();
    tabs.close(0, &source).unwrap();
    assert_eq!(tabs.snapshot(0, &recipient).unwrap().len(), 1);

    tabs.confirm_desktop_cleanup(0, "destroy", &revoked).unwrap();
    assert_eq!(tabs.close(0, &recipient).unwrap_err(), CLOSING);
    tabs.navigate(true);
    assert_eq!(tabs.close(0, &recipient).unwrap_err(), STALE);
}

#[test]
fn desktop_status_serializes_only_ready_approved_loopback() {
    let owners = Default::default();
    let listen = ([127, 0, 0, 1], 3390).into();
    let route = |host: &str| Route::SshLocal {
        server: "ssh-server".into(), listen, destination: Destination { host: host.into(), port: 3389 },
    };
    let encode = |route: &Route, state: &State, protocol| serde_json::to_value(status(
        View { id: TunnelId(1), route, owners: &owners, state }, Vec::new(),
        &Entry { endpoint: String::new(), protocol }, "ssh-server",
    )).unwrap();
    let local = route("::1");
    let other = route("localhost");
    assert_eq!(encode(&local, &State::Ready, Some(Protocol::Rdp))["desktop"], json!({
        "protocol": "rdp", "targetId": "ssh-server", "destination": {"host": "::1", "port": 3389}
    }));
    assert!(encode(&local, &State::Starting, Some(Protocol::Rdp)).get("desktop").is_none());
    assert!(encode(&local, &State::Ready, None).get("desktop").is_none());
    assert!(encode(&other, &State::Ready, Some(Protocol::Rdp)).get("desktop").is_none());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "격리 Ubuntu OpenSSH 서버와 ZXT_R01_LOOPBACK_FIXTURE 필요"]
fn isolated_openssh_desktop_lease_outlives_source_tab() {
    use crate::tunnels::tests::loopback::{Fixture, SERVER};
    use std::{io::{ErrorKind, Read, Write}, net::TcpListener, time::Instant};

    let fixture = Fixture::new();
    let directory = fixture.directory.path();
    let timeout = Duration::from_secs(4);
    let service = TcpListener::bind("127.0.0.1:0").unwrap();
    service.set_nonblocking(true).unwrap();
    let destination = Destination { host: "127.0.0.1".into(), port: service.local_addr().unwrap().port() };
    let listen = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let tabs = TunnelTabs::default();
    let epoch = tabs.epoch();
    let source = tabs.open(epoch, directory, SERVER.into(), "시험 터널".into()).unwrap();
    let id = tabs.start(epoch, directory, &source, PortRequest::Local {
        listen: listen.port(), host: destination.host.clone(), port: destination.port, protocol: Some(Protocol::Rdp),
    }, |description| {
        let ssh = &fixture.ssh.1;
        assert_eq!(description, format!("{}@{}:{}\n{}\n-L {listen} → {}:{}\n서비스: RDP",
            ssh.account, ssh.host, ssh.port, crate::ssh::host_trust::shown(directory, ssh), destination.host, destination.port));
        Ok(true)
    }).unwrap().unwrap();
    let deadline = Instant::now() + timeout;
    loop {
        let snapshot = tabs.snapshot(epoch, &source).unwrap();
        let status = &snapshot[0];
        if status.state == "ready" { break; }
        assert!(status.state == "starting" && Instant::now() < deadline, "SSH 수신 준비 실패: {:?}", status.error);
        thread::sleep(Duration::from_millis(5));
    }

    let (revision, ssh) = &fixture.ssh;
    let mut lease = tabs.open_desktop(epoch, directory, (&source, &id), SERVER, &destination,
        Protocol::Rdp, (*revision, ssh)).unwrap();
    let loss = lease.loss();
    let mut client = lease.take_stream().unwrap();
    client.set_read_timeout(Some(timeout)).unwrap();
    let deadline = Instant::now() + timeout;
    let mut peer = loop {
        match service.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("SSH 전달 서비스 연결: {error}"),
        }
    };
    peer.set_write_timeout(Some(timeout)).unwrap();
    let mut marker = [0; 4];
    peer.write_all(b"RDP1").unwrap();
    client.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"RDP1");

    tabs.close(epoch, &source).unwrap();
    assert!(!loss.is_cancelled());
    peer.write_all(b"RDP2").unwrap();
    client.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"RDP2");
    assert!(!loss.is_cancelled());

    drop(client);
    lease.release().unwrap();
    assert!(loss.is_cancelled());
    let error = TcpStream::connect_timeout(&listen, timeout).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused, "마지막 소유자가 닫힌 뒤 SSH 수신 포트");
}

fn save_draft(directory: &Path, profile: serde_json::Value) {
    let draft = serde_json::from_value::<crate::connections::profile::Draft>(profile).unwrap().validate().unwrap();
    crate::connections::save_test_profile(directory, draft);
}

fn ssm_desktop_draft(directory: &Path, id: &str, protocol: &str, host: &str, port: u16) -> serde_json::Value {
    let mut profile = crate::connections::tests::draft(directory, "work", id);
    let route = json!({"kind": "ssm", "profile": "company-sso", "region": "ap-northeast-2", "instanceId": "i-0123456789abcdef0"});
    let settings = if protocol == "rdp" { json!({"host": host, "port": port, "tlsOnly": false, "route": route}) }
        else { json!({"host": host, "port": port, "route": route}) };
    profile["target"] = json!({"id": id, "groupId": "work", "displayName": "원격 화면", "defaultMethod": protocol, protocol: settings});
    profile
}

#[test]
fn ssm_start_binds_saved_scope_and_fixed_desktop_route_before_approval() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    save_draft(dir.path(), crate::connections::tests::ssm_draft(dir.path()));
    let node = tabs.open(0, dir.path(), "ssm-node".into(), "SSM 탭".into()).unwrap();
    let ssm = |port, host: Option<&str>, protocol| PortRequest::Ssm { listen: 50022, port, host: host.map(Into::into), protocol };
    assert_eq!(tabs.start(0, dir.path(), &node, ssm(5901, Some("vnc.example.test"), Some(Protocol::Vnc)),
        |_| panic!("승인 창을 열었습니다")).unwrap_err(), "VNC SSM 터널은 노드 자신의 서비스만 지원합니다");
    assert!(tabs.start(0, dir.path(), &node, ssm(22, Some("a,b"), None), |_| panic!("승인 창을 열었습니다"))
        .unwrap_err().starts_with("SSM 전달 승인"));
    let declined = tabs.start(0, dir.path(), &node, ssm(22, None, None), |description| {
        assert_eq!(description, "SSM 프로필: company-sso\nSSM 리전: ap-northeast-2\nSSM 관리 노드: i-0123456789abcdef0\n문서: AWS-StartPortForwardingSession\n매개변수: portNumber=22,localPortNumber=50022\nSSM 127.0.0.1:50022 → i-0123456789abcdef0:22");
        Ok(false)
    });
    assert_eq!(declined.unwrap(), None);
    assert!(tabs.document(0).unwrap().entries.is_empty());
    // SSM 대상 탭에서는 SSH 전달을 시작하지 않는다.
    assert_eq!(tabs.start(0, dir.path(), &node, PortRequest::Dynamic { listen: 1080 }, |_| panic!("승인 창을 열었습니다"))
        .unwrap_err(), "저장된 직접 SSH 대상이 필요합니다");

    save_draft(dir.path(), ssm_desktop_draft(dir.path(), "rdp-ssm", "rdp", "rdp.example.test", 3389));
    let desktop = tabs.open(0, dir.path(), "rdp-ssm".into(), "RDP 경로".into()).unwrap();
    for changed in [ssm(3390, Some("rdp.example.test"), Some(Protocol::Rdp)), ssm(3389, None, Some(Protocol::Rdp)),
        ssm(3389, Some("other.example.test"), Some(Protocol::Rdp)), ssm(3389, Some("rdp.example.test"), None)]
    {
        assert_eq!(tabs.start(0, dir.path(), &desktop, changed, |_| panic!("승인 창을 열었습니다")).unwrap_err(),
            "저장된 원격 화면 경로와 전달 요청이 일치하지 않습니다");
    }
    let declined = tabs.start(0, dir.path(), &desktop, ssm(3389, Some("rdp.example.test"), Some(Protocol::Rdp)), |description| {
        assert!(description.contains("문서: AWS-StartPortForwardingSessionToRemoteHost\n매개변수: host=rdp.example.test,portNumber=3389,localPortNumber=50022"));
        assert!(description.ends_with("SSM 127.0.0.1:50022 → i-0123456789abcdef0 → rdp.example.test:3389\n서비스: RDP"));
        Ok(false)
    });
    assert_eq!(declined.unwrap(), None);
    // 다른 저장 대상의 탭에는 공유하지 않는다.
    assert_eq!(tabs.share(0, &node, &desktop, TunnelId(1)).unwrap_err(), "같은 저장 대상의 탭에만 터널을 공유할 수 있습니다");
}

#[test]
fn ssm_status_exposes_only_ready_desktop_destinations() {
    let owners = Default::default();
    let listen = ([127, 0, 0, 1], 50389).into();
    let route = |host: Option<&str>| Route::Ssm { listen, node: "i-0123456789abcdef0".into(), port: 3389, host: host.map(Into::into) };
    let encode = |route: &Route, state: &State, protocol| serde_json::to_value(status(
        View { id: TunnelId(1), route, owners: &owners, state }, Vec::new(),
        &Entry { endpoint: String::new(), protocol }, "rdp-ssm",
    )).unwrap();
    let remote = route(Some("rdp.example.test"));
    assert_eq!(encode(&remote, &State::Ready, Some(Protocol::Rdp))["desktop"], json!({
        "protocol": "rdp", "targetId": "rdp-ssm", "destination": {"host": "rdp.example.test", "port": 3389}
    }));
    assert_eq!(encode(&route(None), &State::Ready, Some(Protocol::Vnc))["desktop"]["destination"], json!({"host": "127.0.0.1", "port": 3389}));
    assert_eq!(encode(&remote, &State::Ready, None)["route"], "SSM 127.0.0.1:50389 → i-0123456789abcdef0 → rdp.example.test:3389");
    assert!(encode(&remote, &State::Starting, Some(Protocol::Rdp)).get("desktop").is_none());
    assert!(encode(&remote, &State::Ready, None).get("desktop").is_none());
}

#[test]
fn ssm_desktop_lease_uses_the_owned_plugin_listener_and_outlives_the_source_tab() {
    use std::io::{Read, Write};

    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    save_draft(dir.path(), ssm_desktop_draft(dir.path(), "vnc-ssm", "vnc", "", 5900));
    let saved = with_saved_route(dir.path(), "vnc-ssm", |saved| saved.unwrap()).unwrap();
    let epoch = tabs.epoch();
    let handle = tabs.open(epoch, dir.path(), "vnc-ssm".into(), "VNC 경로".into()).unwrap();
    let listen = super::super::ssm::tests::bind_loopback().local_addr().unwrap();
    let selector = {
        let mut doc = tabs.document(epoch).unwrap();
        let owner = doc.tabs[&handle].owner.clone();
        let id = doc.tunnels.begin(owner, Route::Ssm { listen, node: "i-0123456789abcdef0".into(), port: 5900, host: None }).unwrap();
        doc.tabs.get_mut(&handle).unwrap().ids.push(id);
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: Some(Protocol::Vnc) });
        let child = super::super::ssm::fixture_child("cli", listen, None, Ok("fixture-0123456789abcdef0"), None).unwrap();
        assert!(doc.tunnels.finish_start(id, Ok(Forward::Ssm(child))).unwrap());
        id.0.to_string()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        let snapshot = tabs.snapshot(epoch, &handle).unwrap();
        let status = serde_json::to_value(&snapshot[0]).unwrap();
        if status["state"] == "ready" { break status; }
        assert!(status["state"] == "starting" && std::time::Instant::now() < deadline, "{status}");
        thread::sleep(Duration::from_millis(20));
    };
    let destination = Destination { host: "127.0.0.1".into(), port: 5900 };
    assert_eq!(status["desktop"], json!({"protocol": "vnc", "targetId": "vnc-ssm", "destination": {"host": "127.0.0.1", "port": 5900}}));
    tabs.preflight_desktop(epoch, (&handle, &selector), "vnc-ssm", &destination, Protocol::Vnc).unwrap();
    assert_eq!(tabs.preflight_desktop(epoch, (&handle, &selector), "vnc-ssm", &Destination { host: "::1".into(), port: 5900 }, Protocol::Vnc)
        .unwrap_err(), "승인된 터널 목적지가 일치하지 않습니다");
    let mut lease = tabs.open_desktop(epoch, dir.path(), (&handle, &selector), "vnc-ssm", &destination, Protocol::Vnc, &saved).unwrap();
    assert_eq!(lease.approval(), Confirmed::from(&saved));
    let mut stream = lease.take_stream().unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    tabs.close(epoch, &handle).unwrap();
    let sample = [0x00, b'\r', b'\n', 0x1b, 0xff];
    stream.write_all(&sample).unwrap();
    let mut echoed = [0; 5];
    stream.read_exact(&mut echoed).unwrap();
    assert_eq!(echoed, sample);
    drop(stream);
    lease.release().unwrap();
    super::super::ssm::tests::assert_closed(listen);
}

#[test]
fn ssm_start_rejects_a_saved_target_changed_during_approval() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let mut profile = crate::connections::tests::ssm_draft(dir.path());
    save_draft(dir.path(), profile.clone());
    let node = tabs.open(0, dir.path(), "ssm-node".into(), "SSM 탭".into()).unwrap();
    let request = PortRequest::Ssm { listen: 50022, port: 22, host: None, protocol: None };
    let result = tabs.start(0, dir.path(), &node, request, |_| {
        // 같은 내용으로 다시 저장해 revision만 바꾼다.
        profile["targetRevision"] = json!(1);
        save_draft(dir.path(), profile.clone());
        Ok(true)
    });
    assert_eq!(result.unwrap_err(), "승인된 SSM 대상 설정이 변경되었습니다");
    let doc = tabs.document(0).unwrap();
    assert!(doc.entries.is_empty());
    assert!(doc.tunnels.entries.is_empty());
    assert!(doc.tabs[&node].ids.is_empty());
}

// 승인을 마친 SSM 시작 기록을 문서에 등록한다.
fn begin_ssm_record(tabs: &TunnelTabs, directory: &Path, listen: std::net::SocketAddr) -> (u64, String, TunnelId) {
    save_draft(directory, crate::connections::tests::ssm_draft(directory));
    let epoch = tabs.epoch();
    let handle = tabs.open(epoch, directory, "ssm-node".into(), "SSM 탭".into()).unwrap();
    let mut doc = tabs.document(epoch).unwrap();
    let owner = doc.tabs[&handle].owner.clone();
    let id = doc.tunnels.begin(owner, Route::Ssm { listen, node: "i-0123456789abcdef0".into(), port: 22, host: None }).unwrap();
    doc.tabs.get_mut(&handle).unwrap().ids.push(id);
    doc.entries.insert(id, Entry { endpoint: String::new(), protocol: None });
    (epoch, handle, id)
}

#[test]
fn closing_the_tab_while_ssm_prepare_waits_cancels_without_spawning() {
    use std::sync::{atomic::{AtomicBool, Ordering}, mpsc};

    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let (epoch, handle, id) = begin_ssm_record(&tabs, dir.path(), ([127, 0, 0, 1], 50022).into());
    let (events, received) = mpsc::channel();
    let spawned = Arc::new(AtomicBool::new(false));
    let worker = start_ssm_worker(Arc::downgrade(&tabs.0), epoch, id, {
        let spawned = spawned.clone();
        move |cancel: CancellationToken| async move {
            events.send("waiting").unwrap();
            tokio::select! {
                () = cancel.cancelled() => events.send("cancelled").unwrap(),
                () = tokio::time::sleep(Duration::from_secs(10)) => events.send("timeout").unwrap(),
            }
            Ok(move || -> Result<SsmChild, String> {
                spawned.store(true, Ordering::SeqCst);
                Err("자식 생성 함수를 호출했습니다".into())
            })
        }
    }).unwrap();
    assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap(), "waiting");
    tabs.close(epoch, &handle).unwrap();
    assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap(), "cancelled");
    worker.join().unwrap();
    assert!(!spawned.load(Ordering::SeqCst));
    let doc = tabs.document(epoch).unwrap();
    assert!(doc.entries.is_empty());
    assert!(doc.tunnels.entries.is_empty());
}

#[test]
fn navigation_right_after_ssm_prepare_skips_registration_and_cleans_created_children() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // 살아 있는 시작 기록은 생성 함수로 자식을 받고, 창 이동이 그 자식을 정리한다.
    // 포트를 열지 않는 가짜 CLI 트리를 쓰고, 정리는 같은 요청의 원격 종료 작업 실행으로 관찰한다.
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let listen = ([127, 0, 0, 1], 50024).into();
    let (epoch, _, id) = begin_ssm_record(&tabs, dir.path(), listen);
    let terminated = Arc::new(AtomicBool::new(false));
    let worker = start_ssm_worker(Arc::downgrade(&tabs.0), epoch, id, {
        let terminated = terminated.clone();
        move |_: CancellationToken| async move {
            Ok(move || super::super::ssm::fixture_child("garbage", listen, None, Ok("fixture-0123456789abcdef0"), Some(terminated)))
        }
    }).unwrap();
    worker.join().unwrap();
    assert!(tabs.document(epoch).unwrap().tunnels.entries[&id].transport.is_some());
    assert!(!terminated.load(Ordering::SeqCst));
    tabs.navigate(false);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !terminated.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < deadline, "창 이동 뒤 생성된 SSM 자식을 정리하지 않았습니다");
        thread::sleep(Duration::from_millis(10));
    }

    // 준비가 끝나기 직전에 창이 이동하면 생성 함수를 호출하지 않고 등록도 하지 않는다.
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let (epoch, _, id) = begin_ssm_record(&tabs, dir.path(), ([127, 0, 0, 1], 50023).into());
    let spawned = Arc::new(AtomicBool::new(false));
    let document = tabs.0.clone();
    let worker = start_ssm_worker(Arc::downgrade(&tabs.0), epoch, id, {
        let spawned = spawned.clone();
        move |_: CancellationToken| async move {
            TunnelTabs(document).navigate(false);
            Ok(move || -> Result<SsmChild, String> {
                spawned.store(true, Ordering::SeqCst);
                Err("자식 생성 함수를 호출했습니다".into())
            })
        }
    }).unwrap();
    worker.join().unwrap();
    assert!(!spawned.load(Ordering::SeqCst));
    let doc = tabs.document(epoch + 1).unwrap();
    assert!(doc.entries.is_empty() && doc.tabs.is_empty());
    assert!(doc.tunnels.entries.is_empty());
}

const PINNED_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti";
const PINNED_SHA: &str = "SHA256:UCUiLr7Pjs9wFFJMDByLgc3NrtdU344OgUM45wZPcIQ";

/// 키 파일 인증의 직접 SSH 대상을 저장하고 서버 키를 고정한다.
fn saved_ssh_target(directory: &Path) -> serde_json::Value {
    let mut profile = crate::connections::tests::ssh_draft(directory);
    profile["target"]["ssh"]["auth"] = json!({"kind":"keyFile", "privateKeyPath": directory.join("client")});
    profile["target"]["ssh"].as_object_mut().unwrap().remove("hostKeyFingerprint");
    save_draft(directory, profile.clone());
    use crate::ssh::{ApprovedHost, Endpoint, TRUST_DIRECTORY, TrustStore};
    let endpoint = Endpoint::new("dev.example.test", 2222).unwrap();
    TrustStore::create(&directory.join(TRUST_DIRECTORY)).unwrap()
        .register(&ApprovedHost::confirm(&endpoint, &endpoint, PINNED_SHA).unwrap(), PINNED_KEY).unwrap();
    profile
}

fn saved_draft(target: &str, host: &str) -> SavedDraft {
    SavedDraft { id: None, target_id: target.into(), host: host.into(), remote_port: 5432, local_port: 15432, auto_start: true }
}

fn saved_state(tabs: &TunnelTabs, epoch: u64, directory: &Path, id: &str) -> (&'static str, Option<String>) {
    let status = tabs.saved_list(epoch, directory).unwrap().into_iter().find(|status| status.saved.id == id).unwrap();
    (status.state, status.error)
}

#[test]
fn saved_tunnel_is_approved_once_on_save_and_starts_without_prompt_until_elements_change() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    let mut profile = saved_ssh_target(directory);
    let declined = tabs.save_saved(0, directory, saved_draft("ssh-server", "127.0.0.1"), None, |description| {
        assert_eq!(description, format!("deploy@dev.example.test:2222\n{PINNED_SHA}\n-L 127.0.0.1:15432 → 127.0.0.1:5432"));
        assert!(tabs.document(0).unwrap().approving);
        Ok(false)
    });
    assert_eq!(declined.unwrap(), None);
    assert!(super::super::saved::load(directory).unwrap().is_empty());
    assert!(!tabs.document(0).unwrap().approving);

    let prompts = Cell::new(0);
    let prompt = |_: String| { prompts.set(prompts.get() + 1); Ok(true) };
    let saved = tabs.save_saved(0, directory, saved_draft("ssh-server", "127.0.0.1"), None, prompt).unwrap().unwrap();
    assert_eq!(prompts.get(), 1);
    assert_eq!(super::super::saved::load(directory).unwrap(), [saved.clone()]);
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("stopped", None));
    let edit = |change: fn(&mut SavedDraft)| {
        let mut draft = saved_draft("ssh-server", "127.0.0.1");
        draft.id = Some(saved.id.clone());
        change(&mut draft);
        draft
    };
    // 자동 시작만 바꾸면 지문이 같아 다시 묻지 않는다.
    let quiet = tabs.save_saved(0, directory, edit(|draft| draft.auto_start = false), None, |_| panic!("다시 물었습니다")).unwrap().unwrap();
    assert_eq!((quiet.approval.as_str(), quiet.auto_start), (saved.approval.as_str(), false));
    // 값을 바꾸면 승인 창이 다시 뜬다.
    let saved = tabs.save_saved(0, directory, edit(|draft| draft.remote_port = 5433), None, prompt).unwrap().unwrap();
    assert_eq!(prompts.get(), 2);
    assert_ne!(saved.approval, quiet.approval);

    // 지문이 같으면 확인 없이 시작 흐름에 들어간다. 터널 탭 상한을 함께 쓰므로 가득 차면 시작하지 못한다.
    for number in 0..LIMIT {
        tabs.open(0, directory, "ssh-server".into(), format!("탭 {number}")).unwrap();
    }
    tabs.start_saved_id(0, directory, &saved.id).unwrap();
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("failed", Some("열 수 있는 터널 탭 수를 초과했습니다".into())));
    assert!(!tabs.document(0).unwrap().tabs.contains_key(&saved_handle(&saved.id)));

    // 대상 revision이 바뀌면 시작하지 않고 승인 필요로 둔다.
    profile["targetRevision"] = json!(1);
    save_draft(directory, profile);
    tabs.start_saved_id(0, directory, &saved.id).unwrap();
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("approval", None));
    assert!(!tabs.document(0).unwrap().tabs.contains_key(&saved_handle(&saved.id)));
    // 다시 저장해 승인하면 승인 필요가 풀린다.
    let mut again = saved_draft("ssh-server", "127.0.0.1");
    (again.id, again.remote_port) = (Some(saved.id.clone()), 5433);
    tabs.save_saved(0, directory, again, None, prompt).unwrap().unwrap();
    assert_eq!(prompts.get(), 3);
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("stopped", None));
}

#[test]
fn saved_tunnel_routes_use_fixed_forwards_and_exclude_desktop_paths() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    save_draft(directory, crate::connections::tests::ssm_draft(directory));
    for (host, document) in [("127.0.0.1", "AWS-StartPortForwardingSession\n매개변수: portNumber=5432,localPortNumber=15432"),
        ("LOCALHOST", "AWS-StartPortForwardingSession\n매개변수: portNumber=5432,localPortNumber=15432"),
        ("db.internal", "AWS-StartPortForwardingSessionToRemoteHost\n매개변수: host=db.internal,portNumber=5432,localPortNumber=15432")]
    {
        let result = tabs.save_saved(0, directory, saved_draft("ssm-node", host), None, |description| {
            assert!(description.contains(&format!("문서: {document}")), "{description}");
            Ok(false)
        });
        assert_eq!(result.unwrap(), None);
    }
    let ssm = with_saved_route(directory, "ssm-node", |route| route.unwrap()).unwrap();
    let request = |host: &str| saved_request(&super::super::saved::Saved { id: String::new(), target_id: "ssm-node".into(),
        host: host.into(), remote_port: 22, local_port: 2222, auto_start: false, approval: String::new() }, &ssm).unwrap();
    assert!(matches!(request("localhost"), PortRequest::Ssm { listen: 2222, port: 22, host: None, protocol: None }));
    assert!(matches!(request("10.0.0.5"), PortRequest::Ssm { host: Some(host), .. } if host == "10.0.0.5"));
    // SSM 경로의 원격 화면 프로필은 저장 터널 대상이 아니다.
    save_draft(directory, ssm_desktop_draft(directory, "rdp-ssm", "rdp", "rdp.example.test", 3389));
    assert_eq!(tabs.save_saved(0, directory, saved_draft("rdp-ssm", "127.0.0.1"), None, |_| panic!("승인 창을 열었습니다"))
        .unwrap_err(), SAVED_ROUTE);
    // 직접 입력 비밀번호 SSH 대상은 전달할 수 없다.
    save_draft(directory, crate::connections::tests::ssh_draft(directory));
    assert_eq!(tabs.save_saved(0, directory, saved_draft("ssh-server", "127.0.0.1"), None, |_| panic!("승인 창을 열었습니다"))
        .unwrap_err(), super::super::ssh::AUTH_REQUIRED);
    assert_eq!(saved_error("로컬 수신 주소 사용 중: 127.0.0.1:15432"), "포트 사용 중");
}

#[test]
fn saved_tunnel_tab_lives_in_the_document_and_is_cleaned_on_stop_delete_and_navigation() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    save_draft(directory, crate::connections::tests::ssm_draft(directory));
    let saved = tabs.save_saved(0, directory, saved_draft("ssm-node", "127.0.0.1"), None, |_| Ok(true)).unwrap().unwrap();
    let handle = saved_handle(&saved.id);
    // 승인을 마친 시작 기록을 합성 탭 소유자로 등록한다.
    let begin = |epoch: u64, result: Option<Result<Forward, String>>| {
        let route = Arc::new(with_saved_route(directory, "ssm-node", |route| route.unwrap()).unwrap());
        tabs.open_as(epoch, handle.clone(), "ssm-node".into(), route, "저장 터널".into()).unwrap();
        let mut doc = tabs.document(epoch).unwrap();
        let owner = doc.tabs[&handle].owner.clone();
        assert_eq!((owner.window.as_str(), owner.tab.as_str()), (epoch.to_string().as_str(), handle.as_str()));
        let id = doc.tunnels.begin(owner, Route::Ssm { listen: ([127, 0, 0, 1], 15432).into(), node: "i-0123456789abcdef0".into(), port: 5432, host: None }).unwrap();
        doc.tabs.get_mut(&handle).unwrap().ids.push(id);
        doc.entries.insert(id, Entry { endpoint: String::new(), protocol: None });
        if let Some(result) = result { doc.tunnels.finish_start(id, result).unwrap(); }
    };
    begin(0, None);
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("starting", None));
    // 실행 중에는 수정하지 않고, 켜기는 같은 터널을 그대로 둔다.
    let mut edit = saved_draft("ssm-node", "127.0.0.1");
    edit.id = Some(saved.id.clone());
    assert_eq!(tabs.save_saved(0, directory, edit, None, |_| panic!("승인 창을 열었습니다")).unwrap_err(), SAVED_RUNNING);
    tabs.start_saved_id(0, directory, &saved.id).unwrap();
    assert_eq!(tabs.document(0).unwrap().tunnels.entries.len(), 1);
    // 끄기는 합성 탭과 전달을 함께 정리한다.
    tabs.stop_saved(0, &saved.id).unwrap();
    let doc = tabs.document(0).unwrap();
    assert!(doc.tabs.is_empty() && doc.entries.is_empty() && doc.tunnels.entries.is_empty());
    drop(doc);
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("stopped", None));

    // 포트 충돌은 짧은 상태로 보인다.
    begin(0, Some(Err("로컬 수신 주소 사용 중: 127.0.0.1:15432".into())));
    assert_eq!(saved_state(&tabs, 0, directory, &saved.id), ("failed", Some("포트 사용 중".into())));
    // 삭제는 전달을 정리하고 파일에서 지운다.
    tabs.delete_saved(0, directory, &saved.id).unwrap();
    assert!(tabs.document(0).unwrap().tabs.is_empty());
    assert!(super::super::saved::load(directory).unwrap().is_empty());

    // 페이지를 다시 읽으면 이전 문서의 저장 터널을 정리한다.
    let saved = tabs.save_saved(0, directory, saved_draft("ssm-node", "127.0.0.1"), None, |_| Ok(true)).unwrap().unwrap();
    let handle = saved_handle(&saved.id);
    let route = Arc::new(with_saved_route(directory, "ssm-node", |route| route.unwrap()).unwrap());
    tabs.open_as(0, handle.clone(), "ssm-node".into(), route, "저장 터널".into()).unwrap();
    tabs.navigate(false);
    let doc = tabs.document(1).unwrap();
    assert!(doc.tabs.is_empty() && doc.tunnels.entries.is_empty());
}

#[test]
fn saved_autostart_runs_once_per_document_epoch() {
    let tabs = TunnelTabs::default();
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    let gone = super::super::saved::Saved { id: "0123456789abcdef0123456789abcdef".into(), target_id: "deleted".into(),
        host: "127.0.0.1".into(), remote_port: 22, local_port: 2222, auto_start: true, approval: "0".repeat(64) };
    let manual = super::super::saved::Saved { id: "fedcba9876543210fedcba9876543210".into(), auto_start: false, ..gone.clone() };
    super::super::saved::modify(directory, |tunnels| { tunnels.extend([gone.clone(), manual.clone()]); Ok(()) }).unwrap();
    tabs.autostart(0, directory).unwrap();
    assert_eq!(saved_state(&tabs, 0, directory, &gone.id), ("missing", None));
    assert_eq!(saved_state(&tabs, 0, directory, &manual.id), ("stopped", None));
    tabs.document(0).unwrap().saved.clear();
    tabs.autostart(0, directory).unwrap();
    assert_eq!(saved_state(&tabs, 0, directory, &gone.id), ("stopped", None));
    tabs.navigate(false);
    tabs.autostart(1, directory).unwrap();
    assert_eq!(saved_state(&tabs, 1, directory, &gone.id), ("missing", None));
    // 이전 문서의 요청은 새 문서에서 자동 시작하지 않는다.
    assert_eq!(tabs.autostart(0, directory).unwrap_err(), STALE);
}

#[test]
fn saved_tunnel_commands_are_registered_in_build_capabilities_and_dispatch() {
    let build = include_str!("../../../build.rs");
    let capabilities = include_str!("../../../capabilities/connections.json");
    for command in [SAVED_LIST, SAVED_SAVE, SAVED_DELETE, SAVED_START, SAVED_STOP, SAVED_AUTOSTART] {
        assert!(handles(command), "{command}");
        assert!(build.contains(&format!("\"{command}\"")), "{command}");
        assert!(capabilities.contains(&format!("\"allow-{}\"", command.replace('_', "-"))), "{command}");
    }
    // 저장 터널 IPC는 알 수 없는 필드를 거부한다.
    assert!(serde_json::from_value::<SavedSave>(json!({"tunnel": {"id": null, "targetId": "t", "host": "h",
        "remotePort": 1, "localPort": 2, "autoStart": false, "direction": "remote"}})).is_err());
    assert!(serde_json::from_value::<NoArgs>(json!({})).is_ok());
}
/// SSH-over-SSM 시험의 가짜 전달 상태다. 시험마다 다른 번호를 쓴다.
struct Gate { opened: AtomicUsize, waiting: AtomicUsize, closed: AtomicUsize, block: std::sync::atomic::AtomicBool }

#[allow(clippy::declare_interior_mutable_const)]
const GATE: Gate = Gate { opened: AtomicUsize::new(0), waiting: AtomicUsize::new(0), closed: AtomicUsize::new(0),
    block: std::sync::atomic::AtomicBool::new(false) };
static GATES: [Gate; 7] = [GATE; 7];

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

struct FakeForward(usize);

impl Transport for FakeForward {
    fn observe(&mut self) -> Observation { Observation::Listening }
    fn close(&mut self) -> io::Result<()> { Ok(()) }
}

impl Drop for FakeForward {
    fn drop(&mut self) { GATES[self.0].closed.fetch_add(1, SeqCst); }
}

/// 막힌 가짜 전달은 취소될 때까지 기다린 뒤 전달을 돌려준다. 버려진 전달은 닫힌 것으로 센다.
fn fake_open<const N: usize>(_: &crate::connections::profile::Ssm, port: u16, cancel: &CancellationToken)
    -> Result<(u16, FakeForward), String>
{
    assert_eq!(port, 2222);
    let gate = &GATES[N];
    gate.opened.fetch_add(1, SeqCst);
    if gate.block.load(SeqCst) {
        gate.waiting.fetch_add(1, SeqCst);
        while !cancel.is_cancelled() { thread::sleep(Duration::from_millis(5)); }
        gate.waiting.fetch_sub(1, SeqCst);
    }
    Ok((40022, FakeForward(N)))
}

fn forwarded_scan(_: &Path, host: &str, port: u16, _: &CancellationToken) -> Result<String, String> {
    assert_eq!((host, port), ("127.0.0.1", 40022));
    Ok(format!("[{host}]:{port} {PINNED_KEY}"))
}

fn fake_prepare<const N: usize>(config: &Path, id: &str, ssh: &Ssh, cancel: &CancellationToken, trust: Option<&Confirm>)
    -> Result<DirectLaunch, String>
{
    let endpoint = crate::ssh::Endpoint::new(&ssh.host, ssh.port).map_err(|error| format!("{error:?}"))?;
    terminal::prepare_saved_with(config, id, ssh, &endpoint, cancel, trust, forwarded_scan, fake_open::<N>)
}

/// 키 파일 인증의 SSH-over-SSM 대상을 저장한다. `pinned`면 서버 키를 고정한다.
fn ssm_ssh_target(directory: &Path, pinned: bool) -> serde_json::Value {
    let mut profile = crate::connections::tests::ssh_draft(directory);
    profile["target"]["ssh"]["auth"] = json!({"kind":"keyFile", "privateKeyPath": directory.join("client")});
    profile["target"]["ssh"].as_object_mut().unwrap().remove("hostKeyFingerprint");
    profile["target"]["ssh"]["transport"] = json!({"kind":"ssm", "profile":"dev-sso", "region":"ap-northeast-2", "instanceId":"i-0123456789abcdef0"});
    save_draft(directory, profile.clone());
    use crate::ssh::{ApprovedHost, Endpoint, TRUST_DIRECTORY, TrustStore};
    let store = TrustStore::create(&directory.join(TRUST_DIRECTORY)).unwrap();
    if pinned {
        let endpoint = Endpoint::new("dev.example.test", 2222).unwrap();
        store.register(&ApprovedHost::confirm(&endpoint, &endpoint, PINNED_SHA).unwrap(), PINNED_KEY).unwrap();
    }
    profile
}

fn ssm_ssh_tabs<const N: usize>(directory: &Path) -> (TunnelTabs, String) {
    let tabs = TunnelTabs::default();
    tabs.0.lock().unwrap().forward = SshForward(fake_prepare::<N>);
    let handle = tabs.open(0, directory, "ssh-server".into(), "SSM SSH 탭".into()).unwrap();
    (tabs, handle)
}

fn local(listen: u16) -> PortRequest {
    PortRequest::Local { listen, host: "127.0.0.1".into(), port: 5432, protocol: None }
}

fn until(done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "기한 안에 상태가 바뀌지 않았습니다");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn ssh_over_ssm_plan_connects_to_the_forward_port() {
    let dir = tempfile::tempdir().unwrap();
    ssm_ssh_target(dir.path(), true);
    let ssh = with_saved_ssh(dir.path(), "ssh-server", |saved| saved.unwrap().1).unwrap();
    let (_, plan) = fake_prepare::<0>(dir.path(), "ssh-server", &ssh, &CancellationToken::new(), None).unwrap().into_parts();
    let config = std::fs::read_to_string(plan.config_path_for_test()).unwrap();
    assert!(config.contains("HostName 127.0.0.1\nPort 40022\n"), "{config}");
    drop(plan);
    assert_eq!(GATES[0].closed.load(SeqCst), 1);
}

#[test]
fn ssh_over_ssm_first_connect_trusts_through_the_forward_and_reuses_the_plan() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, false);
    let (tabs, handle) = ssm_ssh_tabs::<1>(directory);
    let prompts = Arc::new(AtomicUsize::new(0));
    let trust: Confirm = { let prompts = prompts.clone(); Arc::new(move |_, _: &CancellationToken| { prompts.fetch_add(1, SeqCst); Ok(true) }) };
    let id = tabs.start_trusting(0, directory, &handle, local(15433), Some(&trust), |description| {
        assert!(description.contains("전송: SSM · dev-sso · ap-northeast-2 · i-0123456789abcdef0"), "{description}");
        assert!(description.contains(PINNED_SHA), "{description}");
        assert!(tabs.document(0).unwrap().approving);
        Ok(true)
    }).unwrap().unwrap();
    // 승인 전에 연 전달을 시작에 그대로 쓴다.
    assert_eq!((GATES[1].opened.load(SeqCst), prompts.load(SeqCst)), (1, 1));
    assert!(tabs.document(0).unwrap().tabs[&handle].ids.contains(&TunnelId(id.parse().unwrap())));
    tabs.close(0, &handle).unwrap();
    assert_eq!(GATES[1].closed.load(SeqCst), 1);
}

#[test]
fn ssh_over_ssm_declined_trust_approval_or_changed_target_closes_the_forward() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    let profile = ssm_ssh_target(directory, false);
    let (tabs, handle) = ssm_ssh_tabs::<2>(directory);
    let gate = &GATES[2];
    let refuse: Confirm = Arc::new(|_, _: &CancellationToken| Ok(false));
    let result = tabs.start_trusting(0, directory, &handle, local(15434), Some(&refuse), |_| panic!("승인 창을 열었습니다"));
    assert_eq!(result.unwrap_err(), crate::ssh::host_trust::DECLINED);
    assert_eq!((gate.opened.load(SeqCst), gate.closed.load(SeqCst)), (1, 1));
    // 확인 창을 띄울 수 없는 시작은 핀이 없으면 전달을 열지 않는다.
    assert_eq!(tabs.start(0, directory, &handle, local(15434), |_| panic!("승인 창을 열었습니다")).unwrap_err(), "호스트 키 확인 필요");
    assert_eq!(gate.opened.load(SeqCst), 1);
    let accept: Confirm = Arc::new(|_, _: &CancellationToken| Ok(true));
    assert_eq!(tabs.start_trusting(0, directory, &handle, local(15434), Some(&accept), |_| Ok(false)).unwrap(), None);
    // 첫 연결 확인 뒤 터널 승인을 거부하면 연 전달을 닫는다.
    assert_eq!((gate.opened.load(SeqCst), gate.closed.load(SeqCst)), (2, 2));
    // 핀이 생긴 뒤에는 승인 전에 전달을 열지 않고, 승인 창이 떠 있는 동안 대상이 바뀌면 시작하지 않는다.
    let mut changed = profile.clone();
    changed["targetRevision"] = json!(1);
    let result = tabs.start(0, directory, &handle, local(15434), |_| { save_draft(directory, changed); Ok(true) });
    assert_eq!(result.unwrap_err(), "승인된 SSH 접속 설정이 변경되었습니다");
    assert_eq!(gate.opened.load(SeqCst), 2);
    let doc = tabs.document(0).unwrap();
    assert!(!doc.approving && doc.entries.is_empty() && doc.tunnels.entries.is_empty());
}

#[test]
fn pinned_ssh_over_ssm_returns_starting_and_prepares_outside_the_locks() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, true);
    let (tabs, handle) = ssm_ssh_tabs::<3>(directory);
    let gate = &GATES[3];
    gate.block.store(true, SeqCst);
    tabs.start(0, directory, &handle, local(15435), |_| Ok(true)).unwrap().unwrap();
    until(|| gate.waiting.load(SeqCst) == 1);
    // 전달을 기다리는 동안 문서 잠금과 연결 파일 잠금을 얻을 수 있고, 승인 대기 상태가 아니다.
    assert!(!tabs.document(0).unwrap().approving);
    assert!(with_saved_ssh(directory, "ssh-server", |saved| saved.is_some()).unwrap());
    assert_eq!(tabs.snapshot(0, &handle).unwrap()[0].state, "starting");
    // 준비 중에 닫으면 대기를 끊고 늦게 받은 전달을 닫는다.
    tabs.close(0, &handle).unwrap();
    until(|| gate.closed.load(SeqCst) == 1);
    assert_eq!(gate.waiting.load(SeqCst), 0);
    assert!(tabs.document(0).unwrap().tunnels.entries.is_empty());
}

#[test]
fn saved_ssh_over_ssm_tunnels_prepare_concurrently_and_keep_a_running_preparation() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, true);
    let tabs = TunnelTabs::default();
    tabs.0.lock().unwrap().forward = SshForward(fake_prepare::<4>);
    let gate = &GATES[4];
    gate.block.store(true, SeqCst);
    let mut ids = Vec::new();
    for local_port in [15436, 15437] {
        let draft = SavedDraft { local_port, ..saved_draft("ssh-server", "127.0.0.1") };
        ids.push(tabs.save_saved(0, directory, draft, None, |description| {
            assert!(description.contains(PINNED_SHA), "{description}");
            Ok(true)
        }).unwrap().unwrap().id);
    }
    // 핀이 있으면 저장 승인 설명에 전달을 열지 않는다.
    assert_eq!(gate.opened.load(SeqCst), 0);
    tabs.autostart(0, directory).unwrap();
    until(|| gate.waiting.load(SeqCst) == 2);
    for id in &ids {
        assert_eq!(saved_state(&tabs, 0, directory, id), ("starting", None));
    }
    tabs.start_saved_id(0, directory, &ids[0]).unwrap();
    assert_eq!(gate.opened.load(SeqCst), 2);
    tabs.navigate(false);
    until(|| gate.closed.load(SeqCst) == 2);
}

#[test]
fn navigation_cancels_the_first_connect_forward_before_approval() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, false);
    let (tabs, handle) = ssm_ssh_tabs::<5>(directory);
    let gate = &GATES[5];
    gate.block.store(true, SeqCst);
    let trust: Confirm = Arc::new(|_, cancel: &CancellationToken| {
        if cancel.is_cancelled() { return Err("확인 창이 취소되었습니다".into()); }
        Ok(true)
    });
    let result = thread::scope(|scope| {
        let start = scope.spawn(|| tabs.start_trusting(0, directory, &handle, local(15438), Some(&trust), |_| panic!("승인 창을 열었습니다")));
        until(|| gate.waiting.load(SeqCst) == 1);
        // 승인 대기 중에는 다른 시작이 막히고, 문서가 끝나면 전달 대기가 끊긴다.
        assert_eq!(tabs.start(0, directory, &handle, local(15439), |_| Ok(true)).unwrap_err(), APPROVAL_PENDING);
        tabs.navigate(false);
        start.join().unwrap()
    });
    assert_eq!(result.unwrap_err(), "확인 창이 취소되었습니다");
    assert_eq!((gate.waiting.load(SeqCst), gate.closed.load(SeqCst)), (0, 1));
    assert!(!tabs.0.lock().unwrap().approving);
}

// Integration W3: 가짜 aws CLI·플러그인 트리(`tunnels/ssm/fixture.rs`)로 실제 전달 프로세스를 띄운다.
static TERMINATED: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
static FORWARD_PORT: [std::sync::atomic::AtomicU16; 2] = [const { std::sync::atomic::AtomicU16::new(0) }; 2];

struct Flag(usize);
impl Drop for Flag {
    fn drop(&mut self) { TERMINATED[self.0].store(true, SeqCst); }
}

fn fixture_open<const N: usize>(_: &crate::connections::profile::Ssm, port: u16, cancel: &CancellationToken)
    -> Result<(u16, super::super::ssm::SsmChild), String>
{
    assert_eq!(port, 2222);
    let terminated = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (forward, child) = super::super::ssm::fixture_ssh_forward(cancel, terminated.clone())?;
    FORWARD_PORT[N].store(forward, SeqCst);
    // 원격 세션 종료 작업이 실행되면 시험 쪽 표지에 옮긴다.
    thread::spawn(move || {
        let _flag = Flag(N);
        while !terminated.load(SeqCst) { thread::sleep(Duration::from_millis(10)); }
    });
    Ok((forward, child))
}

fn fixture_prepare<const N: usize>(config: &Path, id: &str, ssh: &Ssh, cancel: &CancellationToken, trust: Option<&Confirm>)
    -> Result<DirectLaunch, String>
{
    let endpoint = crate::ssh::Endpoint::new(&ssh.host, ssh.port).map_err(|error| format!("{error:?}"))?;
    terminal::prepare_saved_with(config, id, ssh, &endpoint, cancel, trust, |_, host, port, _| {
        assert_eq!(host, "127.0.0.1");
        assert_eq!(port, FORWARD_PORT[N].load(SeqCst));
        Ok(format!("[{host}]:{port} {PINNED_KEY}"))
    }, fixture_open::<N>)
}

// 이 시험 PC의 Winsock은 connect에서 일시적인 WSAEFAULT를 돌려줄 때가 있어 몇 번 다시 시도한다.
fn listening(port: u16) -> bool {
    (0..5).any(|_| TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1)).is_ok()
        || { thread::sleep(Duration::from_millis(20)); false })
}

fn closed(port: u16) -> bool { !listening(port) }

#[test]
fn executable_forward_first_connect_refusal_ends_the_forward_tree() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, false);
    let tabs = TunnelTabs::default();
    tabs.0.lock().unwrap().forward = SshForward(fixture_prepare::<0>);
    let handle = tabs.open(0, directory, "ssh-server".into(), "SSM SSH 탭".into()).unwrap();
    let refuse: Confirm = Arc::new(|description, _: &CancellationToken| {
        // 확인 창이 뜰 때 가짜 플러그인이 전달 포트에서 수신 중이다.
        assert!(!closed(FORWARD_PORT[0].load(SeqCst)), "{description}");
        Ok(false)
    });
    let result = tabs.start_trusting(0, directory, &handle, local(15440), Some(&refuse), |_| panic!("승인 창을 열었습니다"));
    assert_eq!(result.unwrap_err(), crate::ssh::host_trust::DECLINED);
    until(|| TERMINATED[0].load(SeqCst));
    assert!(closed(FORWARD_PORT[0].load(SeqCst)));
    assert!(tabs.document(0).unwrap().tunnels.entries.is_empty());
}

/// 핀이 있는 대상: 가짜 전달 → 가짜 ssh(`-L` 수신) → 준비 완료 → 닫기 뒤 둘 다 종료.
/// Windows 준비 판정은 ssh 자식이 수신 소켓을 소유하는지만 본다. Unix 판정은 ssh 제어 명령이 필요하다.
#[cfg(windows)]
#[test]
fn executable_pinned_tunnel_becomes_ready_and_closes_both_processes() {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) { *super::super::ssh::TEST_PROGRAM.lock().unwrap() = None; }
    }
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, true);
    let tabs = TunnelTabs::default();
    tabs.0.lock().unwrap().forward = SshForward(fixture_prepare::<1>);
    let handle = tabs.open(0, directory, "ssh-server".into(), "SSM SSH 탭".into()).unwrap();
    *super::super::ssh::TEST_PROGRAM.lock().unwrap() = Some(super::super::ssm::tests::fixture_program().to_owned());
    let _restore = Restore;
    let listen = super::super::ssm::tests::bind_loopback().local_addr().unwrap().port();
    tabs.start(0, directory, &handle, local(listen), |_| Ok(true)).unwrap().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = tabs.snapshot(0, &handle).unwrap().remove(0);
        match status.state {
            "ready" => break,
            "starting" => assert!(std::time::Instant::now() < deadline, "준비 시간 초과"),
            state => panic!("{state}: {:?}", status.error),
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(listening(listen) && listening(FORWARD_PORT[1].load(SeqCst)));
    tabs.close(0, &handle).unwrap();
    until(|| TERMINATED[1].load(SeqCst));
    assert!(closed(listen) && closed(FORWARD_PORT[1].load(SeqCst)));
}

/// 순수 SSM 터널은 연결 시험 때 저장한 계정을 노드 조회 호출자와 대조한다. SSH-over-SSM 대상은 저장한 계정이 없다.
#[test]
fn ssm_tunnel_plan_carries_the_tested_account_and_ssh_over_ssm_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    save_draft(directory, crate::connections::tests::ssm_draft(directory));
    let path = directory.join("connections.json");
    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let ssm = file["targets"].as_array_mut().unwrap().iter_mut().find(|entry| entry["profile"]["id"] == "ssm-node").unwrap();
    ssm["tested_account_id"] = json!("123456789012");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    assert_eq!(tested_account(directory, "ssm-node").unwrap().as_deref(), Some("123456789012"));
    ssm_ssh_target(directory, true);
    assert_eq!(tested_account(directory, "ssh-server").unwrap(), None);
}

#[test]
fn empty_listen_port_picks_a_free_loopback_port_shown_in_the_status() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path();
    ssm_ssh_target(directory, true);
    let (tabs, handle) = ssm_ssh_tabs::<6>(directory);
    let mut shown = String::new();
    let id = tabs.start(0, directory, &handle, PortRequest::Dynamic { listen: 0 }, |description| {
        shown = description;
        Ok(true)
    }).unwrap().unwrap();
    let route = tabs.snapshot(0, &handle).unwrap().into_iter().find(|status| status.id == id).unwrap().route;
    let port: u16 = route.strip_prefix("-D 127.0.0.1:").and_then(|rest| rest.split(' ').next()).unwrap().parse().unwrap();
    assert_ne!(port, 0);
    assert!(shown.contains(&route), "{shown}");
    assert_eq!(PortRequest::Remote { listen: 0, host: "127.0.0.1".into(), port: 22 }.ssh("s".into()).unwrap_err(), "원격 수신 포트가 필요합니다");
    tabs.close(0, &handle).unwrap();
}
