use super::*;
use crate::connections::{SavedSsm, profile::Ssm};

fn record(id: &str) -> Saved {
    Saved { id: id.into(), target_id: "ssh-server".into(), host: "10.0.0.5".into(), remote_port: 5432, local_port: 15432,
        auto_start: true, approval: "a".repeat(64) }
}

const ID: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn saved_tunnels_round_trip_and_replace_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("dev.zxt.desktop");
    assert!(load(&directory).unwrap().is_empty());
    modify(&directory, |tunnels| { tunnels.push(record(ID)); Ok(()) }).unwrap();
    assert_eq!(load(&directory).unwrap(), [record(ID)]);
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(directory.join(FILE)).unwrap()).unwrap();
    assert_eq!(stored, serde_json::json!({"version": 1, "tunnels": [{
        "id": ID, "targetId": "ssh-server", "host": "10.0.0.5", "remotePort": 5432, "localPort": 15432,
        "autoStart": true, "approval": "a".repeat(64),
    }]}));
    // 실패한 변경은 파일을 바꾸지 않고, 임시 파일도 남기지 않는다.
    assert_eq!(modify(&directory, |tunnels| -> Result<(), String> { tunnels.clear(); Err("중단".into()) }).unwrap_err(), "중단");
    assert_eq!(load(&directory).unwrap(), [record(ID)]);
    assert!(!directory.join("tunnels.json.tmp").exists());
    // 연결 설정 잠금을 함께 쓴다.
    assert!(directory.join("connections.lock").is_file());
}

#[test]
fn damaged_saved_tunnels_file_is_backed_up_and_starts_empty() {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().join("dev.zxt.desktop");
    let duplicate = serde_json::to_vec(&serde_json::json!({"version": 1, "tunnels": [record(ID), record(ID)]})).unwrap();
    for damaged in [b"{not json".to_vec(), br#"{"version":2,"tunnels":[]}"#.to_vec(), duplicate] {
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(FILE), &damaged).unwrap();
        assert!(load(&directory).unwrap().is_empty());
        assert_eq!(std::fs::read(directory.join(DAMAGED)).unwrap(), damaged);
        assert!(parse(&std::fs::read(directory.join(FILE)).unwrap()).unwrap().is_empty());
    }
}

#[test]
fn saved_fields_reject_empty_or_control_values() {
    assert!(valid_fields("ssh-server", "db.internal", 5432, 15432).is_ok());
    assert_eq!(valid_fields("", "db", 1, 1), Err("접속 정보가 올바르지 않습니다"));
    for host in ["", "a b", "a\nb", &"a".repeat(254)] {
        assert_eq!(valid_fields("ssh-server", host, 1, 1), Err("IP가 올바르지 않습니다"));
    }
    assert_eq!(valid_fields("ssh-server", "db", 0, 1), Err("포트가 올바르지 않습니다"));
    assert_eq!(valid_fields("ssh-server", "db", 1, 0), Err("포트가 올바르지 않습니다"));
    assert!(valid_id(ID));
    assert!(!valid_id("../0123456789abcdef0123456789abc"));
    assert!(!valid_id(&ID.to_uppercase()));
}

#[test]
fn every_approval_element_changes_the_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let ssm = |profile: &str, region: &str, node: &str| SavedRoute::Ssm(SavedSsm {
        revision: std::num::NonZeroU64::new(1).unwrap(),
        target: Ssm { profile: profile.into(), region: region.into(), instance_id: node.into() },
        desktop: None,
    });
    let base = record(ID);
    let route = ssm("company-sso", "ap-northeast-2", "i-0123456789abcdef0");
    let approved = approval(dir.path(), &base, &route).unwrap();
    assert_eq!(approved.len(), 64);
    // 자동 시작은 지문 요소가 아니다.
    assert_eq!(approval(dir.path(), &Saved { auto_start: false, ..base.clone() }, &route).unwrap(), approved);
    let changed = [
        approval(dir.path(), &Saved { target_id: "other".into(), ..base.clone() }, &route),
        approval(dir.path(), &Saved { host: "10.0.0.6".into(), ..base.clone() }, &route),
        approval(dir.path(), &Saved { remote_port: 5433, ..base.clone() }, &route),
        approval(dir.path(), &Saved { local_port: 15433, ..base.clone() }, &route),
        approval(dir.path(), &base, &ssm("other", "ap-northeast-2", "i-0123456789abcdef0")),
        approval(dir.path(), &base, &ssm("company-sso", "us-east-1", "i-0123456789abcdef0")),
        approval(dir.path(), &base, &ssm("company-sso", "ap-northeast-2", "i-0123456789abcdef1")),
    ];
    for fingerprint in changed {
        assert_ne!(fingerprint.unwrap(), approved);
    }
}
