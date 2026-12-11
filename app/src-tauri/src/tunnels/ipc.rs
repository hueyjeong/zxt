use std::{collections::HashMap, net::TcpStream, num::NonZeroU64, path::Path, sync::{Arc, Mutex, Weak}, thread, time::Duration};

use serde::{Deserialize, Serialize};
use tauri::{Manager, Webview, ipc::{Invoke, InvokeBody}};
use tokio_util::sync::CancellationToken;

use crate::{
    connections::{SavedRoute, SavedSsm, profile::{Ssh, SshAuth, SshTransport}, with_saved_route, with_saved_ssh},
    ssh::{host_trust::{self, Confirm}, registration::confirm_tunnel, terminal::{self, DirectLaunch}},
    workspace_window::EXPIRED,
};

use super::{Destination, Observation, Owner, Route, State, Transport, TunnelId, Tunnels, View,
    ssh::{SshChild, require_supported_listener},
    ssm::{ForwardPlan, SsmChild},
    transport::{Listener, SshPlan, SshServerPolicy}};

const OPEN: &str = "tunnel_tab_open";
const START: &str = "tunnel_start";
const STATUS: &str = "tunnel_status";
const SHARE: &str = "tunnel_share";
const CLOSE: &str = "tunnel_tab_close";
const SAVED_LIST: &str = "tunnel_saved_list";
const SAVED_SAVE: &str = "tunnel_saved_save";
const SAVED_DELETE: &str = "tunnel_saved_delete";
const SAVED_START: &str = "tunnel_saved_start";
const SAVED_STOP: &str = "tunnel_saved_stop";
const SAVED_AUTOSTART: &str = "tunnel_saved_autostart";
const SAVED_MISSING: &str = "저장된 터널을 찾을 수 없습니다";
const SAVED_RUNNING: &str = "실행 중에는 수정할 수 없습니다";
const SAVED_ROUTE: &str = "저장된 직접 SSH 또는 SSM 대상이 필요합니다";
const STALE: &str = "터널 탭이 닫혔습니다";
const CLOSING: &str = "창을 닫는 중입니다";
const APPROVAL_PENDING: &str = "열려 있는 SSH 터널 승인 창을 먼저 닫으세요";
const LIMIT: usize = 32;

#[derive(Default)]
pub(crate) struct TunnelTabs(Arc<Mutex<Document>>);

#[derive(Default)]
struct Document {
    epoch: u64,
    destroyed: bool,
    approving: bool,
    close_request: Option<String>,
    tabs: HashMap<String, Tab>,
    entries: HashMap<TunnelId, Entry>,
    tunnels: Tunnels<Forward>,
    /// 저장 터널이 이 문서에서 시작하지 못한 이유다.
    saved: HashMap<String, SavedEnd>,
    autostarted: bool,
    forward: SshForward,
    /// 문서가 끝나면 취소된다. 승인 전 전달 준비와 첫 연결 확인을 끊는다.
    ended: CancellationToken,
}

/// SSH-over-SSM 접속 계획을 준비한다. `trust`가 있으면 핀이 없을 때 전달을 연 포트로 첫 연결 확인을 한다.
type PrepareSsh = fn(&Path, &str, &Ssh, &CancellationToken, Option<&Confirm>) -> Result<DirectLaunch, String>;

/// 시험은 가짜 전달을 여는 함수로 바꾼다.
struct SshForward(PrepareSsh);

impl Default for SshForward {
    fn default() -> Self {
        Self(|config, id, ssh, cancel, trust| match trust {
            Some(trust) => terminal::saved_trusting(config, id, ssh, cancel, trust),
            None => terminal::saved(config, id, ssh, cancel),
        })
    }
}

/// SSH-over-SSM 대상의 지문이다. 핀이 있으면 AWS를 부르지 않는다.
/// 핀이 없으면 전달을 열어 첫 연결 확인을 하고, 연 접속 계획을 함께 돌려준다.
fn ssm_fingerprint(directory: &Path, server: &str, ssh: &Ssh, trust: Option<&Confirm>, prepare: PrepareSsh, cancel: &CancellationToken)
    -> Result<(String, Option<DirectLaunch>), String>
{
    if let Some(fingerprint) = host_trust::pinned(directory, ssh)? { return Ok((fingerprint, None)); }
    let launch = prepare(directory, server, ssh, cancel, trust)?;
    Ok((host_trust::required(directory, ssh)?, Some(launch)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SavedEnd {
    Approval,
    Missing,
    Failed(String),
}

impl Document {
    fn ensure_not_closing(&self) -> Result<(), &'static str> {
        if self.close_request.is_some() { return Err(CLOSING); }
        Ok(())
    }

    // SSM 준비 작업이 끝났을 때 같은 문서의 같은 시작 기록만 핸들을 받는다.
    fn starting(&self, epoch: u64, id: TunnelId) -> bool {
        !self.destroyed && self.epoch == epoch && self.tunnels.entries.get(&id)
            .is_some_and(|tunnel| matches!(tunnel.state, State::Starting) && tunnel.transport.is_none())
    }
}

/// 터널 등록부가 소유하는 전달 자식이다.
pub(crate) enum Forward {
    Ssh(SshChild),
    Ssm(SsmChild),
}

impl From<SshChild> for Forward {
    fn from(child: SshChild) -> Self { Self::Ssh(child) }
}

impl From<SsmChild> for Forward {
    fn from(child: SsmChild) -> Self { Self::Ssm(child) }
}

impl Forward {
    fn open_stream(&mut self, address: std::net::SocketAddr) -> Result<TcpStream, String> {
        match self {
            Self::Ssh(child) => child.open_stream(address),
            Self::Ssm(child) => child.open_stream(address),
        }
    }
}

impl Transport for Forward {
    fn observe(&mut self) -> Observation {
        match self {
            Self::Ssh(child) => child.observe(),
            Self::Ssm(child) => child.observe(),
        }
    }

    fn close(&mut self) -> std::io::Result<()> {
        match self {
            Self::Ssh(child) => child.close(),
            Self::Ssm(child) => child.close(),
        }
    }
}

struct Tab {
    owner: Owner,
    target: String,
    saved: Arc<SavedRoute>,
    label: String,
    ids: Vec<TunnelId>,
}

/// RDP·VNC 작업이 화면 승인 전에 읽은 저장 경로의 신원이다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirmed<'a> {
    Ssh(NonZeroU64, &'a Ssh),
    Ssm(&'a SavedSsm),
}

impl<'a> From<(NonZeroU64, &'a Ssh)> for Confirmed<'a> {
    fn from((revision, ssh): (NonZeroU64, &'a Ssh)) -> Self { Self::Ssh(revision, ssh) }
}

impl<'a> From<&'a SavedRoute> for Confirmed<'a> {
    fn from(saved: &'a SavedRoute) -> Self {
        match saved {
            SavedRoute::Ssh((revision, ssh)) => Self::Ssh(*revision, ssh),
            SavedRoute::Ssm(ssm) => Self::Ssm(ssm),
        }
    }
}

/// 원격 화면 경로로 쓸 수 있는 저장 대상(직접 SSH 또는 SSM)을 읽는다.
pub(crate) fn load_route(directory: &Path, target: &str) -> Result<SavedRoute, String> {
    with_saved_route(directory, target, |saved| saved)?
        .filter(|saved| !matches!(saved, SavedRoute::Ssh((_, ssh)) if !matches!(ssh.transport, SshTransport::Direct {})))
        .ok_or_else(|| "저장된 직접 SSH 또는 SSM 경로가 필요합니다".into())
}

/// 승인 창에 표시할 경로 신원이다.
pub(crate) fn describe_route(saved: &SavedRoute, directory: &Path) -> String {
    match saved {
        SavedRoute::Ssh((_, ssh)) => format!("SSH 서버: {}:{}\nSSH 계정: {}\nSSH 호스트 키: {}",
            ssh.host, ssh.port, ssh.account, crate::ssh::host_trust::shown(directory, ssh)),
        SavedRoute::Ssm(ssm) => format!("SSM 프로필: {}\nSSM 리전: {}\nSSM 관리 노드: {}",
            ssm.target.profile, ssm.target.region, ssm.target.instance_id),
    }
}

/// 같은 경로 신원에만 묶는 짧은 범위 이름이다.
/// 범위에는 실제 핀 지문을 넣어 핀이 바뀌면 범위도 바뀐다.
pub(crate) fn route_scope(saved: &SavedRoute, directory: &Path) -> String {
    match saved {
        SavedRoute::Ssh((_, ssh)) => format!("ssh://{}@[{}]:{}#{}", ssh.account, ssh.host, ssh.port, crate::ssh::host_trust::shown(directory, ssh)),
        SavedRoute::Ssm(ssm) => format!("ssm://{}@{}/{}", ssm.target.profile, ssm.target.region, ssm.target.instance_id),
    }
}

fn route_kind(saved: &SavedRoute) -> &'static str {
    match saved { SavedRoute::Ssh(_) => "SSH", SavedRoute::Ssm(_) => "SSM" }
}

/// 한 줄 경로 표시다.
pub(crate) fn route_title(saved: &SavedRoute) -> String {
    match saved {
        SavedRoute::Ssh((_, ssh)) => format!("SSH 터널: {}@[{}]:{}", ssh.account, ssh.host, ssh.port),
        SavedRoute::Ssm(ssm) => format!("SSM 터널: {} · {} · {}", ssm.target.profile, ssm.target.region, ssm.target.instance_id),
    }
}

fn ssh_endpoint(ssh: &Ssh) -> String {
    let host = &ssh.host;
    let host_port = if host.contains(':') { format!("[{host}]:{}", ssh.port) } else { format!("{host}:{}", ssh.port) };
    format!("{}@{host_port}", ssh.account)
}

fn random_id() -> Result<String, getrandom::Error> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(nonce)))
}

fn saved_handle(id: &str) -> String { format!("saved:{id}") }

/// SSM은 노드 자신의 포트면 `AWS-StartPortForwardingSession`, 그 밖의 호스트면 `...ToRemoteHost`를 쓴다.
fn ssm_host(host: &str) -> Option<String> {
    (!(host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))).then(|| host.into())
}

/// 탭 터널의 로컬 수신 포트다. 비워 둔 요청(0)은 루프백의 빈 포트를 고른다. 고른 포트는 상태의 경로 표시에 나온다.
fn local_listen(port: u16) -> Result<u16, String> {
    if port != 0 { return Ok(port); }
    let pick = || std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).and_then(|listener| listener.local_addr());
    // 일부 Windows 환경은 bind에서 일시적인 WSAEFAULT를 돌려준다. 몇 번만 다시 고른다.
    let mut result = pick();
    for _ in 0..5 {
        if result.is_ok() { break; }
        thread::sleep(Duration::from_millis(10));
        result = pick();
    }
    result.map(|address| address.port()).map_err(|error| format!("빈 수신 포트 선택: {error}"))
}

/// 연결 시험 때 저장한 SSM 계정이다. SSM 대상만 저장하고, SSH-over-SSM·RDP·VNC 경로 대상은 없다.
fn tested_account(directory: &Path, target: &str) -> Result<Option<String>, String> {
    crate::connections::with_saved_method(directory, target, |_, account| Ok(account.map(str::to_owned)))
}

/// 저장 터널의 전달 요청이다. SSH는 `-L` 고정, 수신 주소는 127.0.0.1이다.
fn saved_request(saved: &super::saved::Saved, route: &SavedRoute) -> Result<PortRequest, String> {
    let (listen, port) = (saved.local_port, saved.remote_port);
    match route {
        SavedRoute::Ssh((_, ssh)) => {
            if !matches!(ssh.auth, SshAuth::Agent { .. } | SshAuth::KeyFile { .. } | SshAuth::SavedPassword {}) {
                return Err(super::ssh::AUTH_REQUIRED.into());
            }
            Ok(PortRequest::Local { listen, host: saved.host.clone(), port, protocol: None })
        }
        SavedRoute::Ssm(ssm) if ssm.desktop.is_none() => Ok(PortRequest::Ssm { listen, port, host: ssm_host(&saved.host), protocol: None }),
        SavedRoute::Ssm(_) => Err(SAVED_ROUTE.into()),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedStatus {
    #[serde(flatten)]
    saved: super::saved::Saved,
    state: &'static str,
    error: Option<String>,
}

struct Entry {
    endpoint: String,
    protocol: Option<Protocol>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Protocol { Rdp, Vnc }

#[derive(Deserialize)]
#[serde(tag = "direction", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
enum PortRequest {
    Local { listen: u16, host: String, port: u16, protocol: Option<Protocol> },
    Remote { listen: u16, host: String, port: u16 },
    Dynamic { listen: u16 },
    /// `host`가 없으면 노드 자신의 포트, 있으면 노드에서 접속하는 원격 호스트다.
    Ssm { listen: u16, port: u16, host: Option<String>, protocol: Option<Protocol> },
}

impl PortRequest {
    fn ssh(self, server: String) -> Result<(Route, SshServerPolicy, Option<Protocol>), String> {
        let address = |port| std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let result = match self {
            Self::Remote { listen: 0, .. } => return Err("원격 수신 포트가 필요합니다".into()),
            Self::Local { listen, host, port, protocol } => {
                let listen = local_listen(listen)?;
                if protocol == Some(Protocol::Vnc) && !matches!(host.as_str(), "127.0.0.1" | "::1") {
                    return Err("VNC 터널은 SSH 서버의 루프백 서비스만 지원합니다".into());
                }
                (Route::SshLocal { server, listen: address(listen), destination: Destination { host, port } },
                    SshServerPolicy::FixedLocal, protocol)
            }
            Self::Remote { listen, host, port } => {
                require_supported_listener(Listener::Remote(address(listen)))?;
                (Route::SshRemote { server, listen: address(listen), destination: Destination { host, port } },
                    SshServerPolicy::ExactRemoteLoopback, None)
            }
            Self::Dynamic { listen } => (Route::SshDynamic { server, listen: address(local_listen(listen)?) },
                SshServerPolicy::DestinationRestrictedSocks, None),
            Self::Ssm { .. } => return Err("SSM 전달은 저장된 SSM 경로에서 시작합니다".into()),
        };
        Ok(result)
    }
}

#[derive(Serialize)]
struct Status {
    id: String,
    endpoint: String,
    route: String,
    owners: Vec<String>,
    state: &'static str,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop: Option<DesktopStatus>,
    /// 순수 SSM과 SSH-over-SSM 터널이다. 준비 중 표시에 쓴다.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ssm: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopStatus {
    protocol: Protocol,
    target_id: String,
    destination: DesktopDestination,
}

#[derive(Serialize)]
struct DesktopDestination {
    host: String,
    port: u16,
}

fn route_label(route: &Route) -> String {
    let forward = |listen: &std::net::SocketAddr, destination: &Destination| {
        let Destination { host, port } = destination;
        if host.contains(':') { format!("{listen} → [{host}]:{port}") }
        else { format!("{listen} → {host}:{port}") }
    };
    match route {
        Route::SshLocal { listen, destination, .. } => format!("-L {}", forward(listen, destination)),
        Route::SshRemote { listen, destination, .. } => format!("-R {}", forward(listen, destination)),
        Route::SshDynamic { listen, .. } => format!("-D {listen} → SOCKS"),
        Route::Ssm { listen, node, port, host: None } => format!("SSM {listen} → {node}:{port}"),
        Route::Ssm { listen, node, port, host: Some(host) } if host.contains(':') => format!("SSM {listen} → {node} → [{host}]:{port}"),
        Route::Ssm { listen, node, port, host: Some(host) } => format!("SSM {listen} → {node} → {host}:{port}"),
    }
}

// 노드 자신의 서비스는 문서가 노드의 localhost로 접속하므로 루프백 목적지로 표시한다.
fn ssm_destination(host: &Option<String>, port: u16) -> Destination {
    Destination { host: host.clone().unwrap_or_else(|| "127.0.0.1".into()), port }
}

fn status(view: View<'_>, owners: Vec<String>, entry: &Entry, target: &str) -> Status {
    let (state, end) = match view.state {
        State::Starting => ("starting", None),
        State::Ready => ("ready", None),
        State::Failed(end) => ("failed", Some(end)),
        State::Disconnected(end) => ("disconnected", Some(end)),
    };
    let destination = match view.route {
        Route::SshLocal { destination, .. } => Some(destination.clone()),
        Route::Ssm { host, port, .. } => Some(ssm_destination(host, *port)),
        _ => None,
    };
    let desktop = match (view.state, destination, entry.protocol) {
        (State::Ready, Some(destination), Some(protocol))
            if desktop_listener(view.route, target, &destination).is_ok() => Some(DesktopStatus {
                protocol, target_id: target.into(), destination: DesktopDestination { host: destination.host, port: destination.port },
            }),
        _ => None,
    };
    Status { id: view.id.0.to_string(), endpoint: entry.endpoint.clone(), route: route_label(view.route), owners, state, desktop, ssm: false,
        error: end.map(|end| match &end.cleanup_error {
            Some(error) => format!("{} · 종료 확인 불가: {error}", end.reason),
            None => end.reason.clone(),
        }) }
}

/// 소켓을 넘겨받은 작업도 종료할 때까지 이 임대를 보관한다.
#[allow(dead_code, reason = "R02·R03의 네이티브 세션에서 사용")]
pub(crate) struct DesktopLease {
    document: Weak<Mutex<Document>>,
    epoch: u64,
    id: TunnelId,
    owner: Option<Owner>,
    target: String,
    route: Arc<SavedRoute>,
    destination: Destination,
    protocol: Protocol,
    stream: Option<TcpStream>,
    loss: CancellationToken,
}

#[allow(dead_code, reason = "R02·R03의 네이티브 세션에서 사용")]
impl DesktopLease {
    pub(crate) fn target(&self) -> &str { &self.target }
    pub(crate) fn route(&self) -> &SavedRoute { &self.route }
    pub(crate) fn approval(&self) -> Confirmed<'_> { self.route.as_ref().into() }
    pub(crate) fn destination(&self) -> &Destination { &self.destination }
    pub(crate) fn protocol(&self) -> Protocol { self.protocol }
    pub(crate) fn loss(&self) -> CancellationToken { self.loss.child_token() }

    /// 철회와 직렬화할 비차단 I/O 한 번만 실행한다. 콜백은 임대나 터널 등록부에 재진입할 수 없다.
    pub(crate) fn while_live<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let document = self.document.upgrade()?;
        let doc = document.lock().ok()?;
        if doc.destroyed || doc.epoch != self.epoch || self.loss.is_cancelled() {
            return None;
        }
        let route = doc.tunnels.entries.get(&self.id)?;
        if !matches!(route.state, State::Ready) || !route.owners.contains(self.owner.as_ref()?) {
            return None;
        }
        let result = f();
        drop(doc);
        Some(result)
    }

    pub(crate) fn take_stream(&mut self) -> Result<TcpStream, String> {
        if self.loss.is_cancelled() { return Err(STALE.into()); }
        self.stream.take().ok_or_else(|| "터널 소켓을 이미 인계했습니다".into())
    }

    /// 그래픽 세션이 인계받은 소켓을 닫은 뒤 차단 작업에서 호출한다.
    pub(crate) fn release(mut self) -> Result<(), DesktopCleanupError> {
        self.release_inner().map_err(|(owner, reason)| DesktopCleanupError {
            document: self.document.clone(), epoch: self.epoch, id: self.id, window: owner.window,
            kind: route_kind(&self.route), reason,
        })
    }

    fn release_inner(&mut self) -> Result<(), (Owner, String)> {
        let Some(owner) = self.owner.take() else { return Ok(()) };
        let document = self.document.upgrade();
        let doc = document.as_ref().map(|document| document.lock().unwrap());
        self.loss.cancel();
        drop(self.stream.take());
        let Some(mut doc) = doc.filter(|doc| !doc.destroyed && doc.epoch == self.epoch) else { return Ok(()) };
        let result = doc.tunnels.release(self.id, &owner);
        if !doc.tunnels.entries.contains_key(&self.id) {
            doc.entries.remove(&self.id);
        }
        let reason = match result {
            Err(error) => error.to_string(),
            // 창 닫기 확인이 먼저 임대를 철회했더라도 같은 자식의 종료 오류를 돌려준다.
            Ok(false) => match doc.tunnels.desktop_cleanup_error(self.id, &owner.window) {
                Some(error) => error.into(),
                None => return Ok(()),
            },
            Ok(true) => return Ok(()),
        };
        Err((owner, reason))
    }
}

/// 같은 그래픽 탭에만 보관하는 종료 재확인 권한. 전송 경로나 프로세스를 새로 찾지 않는다.
#[derive(Debug)]
pub(crate) struct DesktopCleanupError {
    document: Weak<Mutex<Document>>,
    epoch: u64,
    id: TunnelId,
    window: String,
    kind: &'static str,
    reason: String,
}

impl std::fmt::Display for DesktopCleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} 터널 종료 확인 불가: {}", self.kind, self.reason)
    }
}

impl DesktopCleanupError {
    /// 현재 문서의 같은 핸들만 재확인한다. 실패하면 같은 오류 값을 보관한다.
    pub(crate) fn retry(&mut self) -> Result<(), String> {
        let document = self.document.upgrade().ok_or(STALE)?;
        let mut doc = document.lock().unwrap();
        if doc.destroyed || doc.epoch != self.epoch { return Err(STALE.into()); }
        if let Err(error) = doc.tunnels.retry_desktop_cleanup(self.id, &self.window) {
            self.reason = error.to_string();
            return Err(self.to_string());
        }
        Ok(())
    }
}

impl Drop for DesktopLease {
    fn drop(&mut self) {
        if let Err((_, reason)) = self.release_inner() {
            // 작업이 사라져도 실패한 자식은 문서의 종료 확인 대상에 남는다.
            eprintln!("{} 터널 종료 확인 불가: {reason}", route_kind(&self.route));
        }
    }
}

// 터널 탭을 닫아도 전달 자식 종료를 확인한다. 작업은 활성 전달당 하나다.
fn watch_desktop_route(document: Weak<Mutex<Document>>, epoch: u64, id: TunnelId, loss: CancellationToken) -> std::io::Result<()> {
    thread::Builder::new().name("desktop-tunnel".into()).spawn(move || loop {
        thread::sleep(Duration::from_millis(100));
        let Some(document) = document.upgrade() else { break; };
        let mut doc = document.lock().unwrap();
        if loss.is_cancelled() || doc.epoch != epoch
            || !doc.tunnels.observe_route(id).is_some_and(|route| matches!(route.state, State::Ready))
        {
            break;
        }
    })?;
    Ok(())
}

fn desktop_listener(route: &Route, target: &str, expected: &Destination) -> Result<std::net::SocketAddr, String> {
    if let Route::Ssm { listen, port, host, .. } = route {
        // 대상 일치는 호출자가 탭의 저장 대상으로 확인한다.
        if listen.ip() != std::net::Ipv4Addr::LOCALHOST || listen.port() == 0 {
            return Err("승인된 로컬 SSM 수신 주소가 일치하지 않습니다".into());
        }
        if *port == 0 || ssm_destination(host, *port) != *expected {
            return Err("승인된 터널 목적지가 일치하지 않습니다".into());
        }
        return Ok(*listen);
    }
    let Route::SshLocal { server, listen, destination } = route else { return Err("로컬 SSH 전달이 필요합니다".into()); };
    if listen.ip() != std::net::Ipv4Addr::LOCALHOST || listen.port() == 0 {
        return Err("승인된 로컬 SSH 수신 주소가 일치하지 않습니다".into());
    }
    if server != target || destination != expected || destination.port == 0
        || !matches!(destination.host.as_str(), "127.0.0.1" | "::1")
    {
        return Err("승인된 터널 목적지가 일치하지 않습니다".into());
    }
    Ok(*listen)
}

impl TunnelTabs {
    pub(crate) fn epoch(&self) -> u64 { self.0.lock().unwrap().epoch }

    /// 작업자에서만 실행한다. 성공한 게이트는 창이 파괴될 때까지 유지한다.
    /// 실패한 닫기 요청은 입력을 복원하기 전에 같은 ID로 게이트를 해제한다.
    pub(crate) fn confirm_desktop_cleanup(&self, epoch: u64, request_id: &str, revoked: &CancellationToken) -> Result<(), String> {
        let mut doc = self.document(epoch).map_err(|_| EXPIRED)?;
        if revoked.is_cancelled() { return Err(EXPIRED.into()); }
        doc.ensure_not_closing()?;
        if doc.approving { return Err(APPROVAL_PENDING.into()); }
        doc.close_request = Some(request_id.into());
        let Document { entries, tunnels, .. } = &mut *doc;
        tunnels.confirm_desktop_cleanup(&epoch.to_string(), |id| { entries.remove(&id); })
            .map_err(|error| format!("터널 종료 확인 불가: {error}"))
    }

    pub(crate) fn release_desktop_close_gate(&self, epoch: u64, request_id: &str) {
        if let Ok(mut doc) = self.document(epoch)
            && doc.close_request.as_deref() == Some(request_id)
        {
            doc.close_request = None;
        }
    }

    pub(crate) fn navigate(&self, destroyed: bool) {
        let mut doc = self.0.lock().unwrap();
        if doc.destroyed { return; }
        let window = doc.epoch.to_string();
        std::mem::take(&mut doc.ended).cancel();
        doc.epoch += 1;
        doc.destroyed = destroyed;
        doc.close_request = None;
        doc.tabs.clear();
        doc.entries.clear();
        doc.saved.clear();
        doc.autostarted = false;
        doc.tunnels.revoke_desktops();
        let mut old = std::mem::take(&mut doc.tunnels);
        drop(doc);
        for (id, error) in old.close_window(&window) {
            if let Err(retry) = old.retry_cleanup(id) {
                eprintln!("터널 종료 확인 불가: {error}; {retry}");
            }
        }
    }

    fn document(&self, epoch: u64) -> Result<std::sync::MutexGuard<'_, Document>, &'static str> {
        let doc = self.0.lock().unwrap();
        if doc.epoch != epoch || doc.destroyed { return Err(STALE); }
        Ok(doc)
    }

    fn writable_document(&self, epoch: u64) -> Result<std::sync::MutexGuard<'_, Document>, &'static str> {
        let doc = self.document(epoch)?;
        doc.ensure_not_closing()?;
        Ok(doc)
    }

    fn open(&self, epoch: u64, directory: &Path, target: String, label: String) -> Result<String, String> {
        if label.is_empty() || label.len() > 256 || label.chars().any(char::is_control) { return Err("터널 탭 이름이 올바르지 않습니다".into()); }
        let saved = Arc::new(with_saved_route(directory, &target, |saved| saved)?
            .ok_or("저장된 SSH 또는 SSM 대상이 필요합니다")?);
        self.open_as(epoch, random_id().map_err(|_| "터널 탭 ID를 발급할 수 없습니다")?, target, saved, label)
    }

    /// 저장 터널은 `saved:<id>` 합성 탭으로 등록해 탭 수 상한과 문서 수명을 다른 터널 탭과 함께 쓴다.
    fn open_as(&self, epoch: u64, handle: String, target: String, saved: Arc<SavedRoute>, label: String) -> Result<String, String> {
        let mut doc = self.writable_document(epoch)?;
        if doc.tabs.len() >= LIMIT { return Err("열 수 있는 터널 탭 수를 초과했습니다".into()); }
        let owner = doc.tunnels.open_tab(&epoch.to_string(), &handle).ok_or(STALE)?;
        doc.tabs.insert(handle.clone(), Tab { owner, target, saved, label, ids: Vec::new() });
        Ok(handle)
    }

    #[cfg(test)]
    fn start(&self, epoch: u64, directory: &Path, handle: &str, request: PortRequest,
             confirm: impl FnOnce(String) -> Result<bool, String>) -> Result<Option<String>, String> {
        self.start_trusting(epoch, directory, handle, request, None, confirm)
    }

    /// `trust`는 SSH 서버 키가 등록되지 않았을 때 터널 승인 창보다 먼저 띄우는 첫 연결 확인 창이다.
    fn start_trusting(&self, epoch: u64, directory: &Path, handle: &str, request: PortRequest,
             trust: Option<&Confirm>,
             confirm: impl FnOnce(String) -> Result<bool, String>) -> Result<Option<String>, String> {
        let (target, owner, saved) = {
            let doc = self.writable_document(epoch)?;
            let tab = doc.tabs.get(handle).filter(|tab| doc.tunnels.is_open(&tab.owner)).ok_or(STALE)?;
            (tab.target.clone(), tab.owner.clone(), tab.saved.clone())
        };
        if matches!(request, PortRequest::Ssm { .. }) {
            return self.start_ssm(epoch, directory, handle, (target, owner, saved), request, confirm);
        }
        let SavedRoute::Ssh(approved) = saved.as_ref() else {
            return Err("저장된 직접 SSH 대상이 필요합니다".into());
        };
        let (_, ssh) = approved;
        let (route, policy, protocol) = request.ssh(target.clone())?;
        if !matches!(ssh.auth, SshAuth::Agent { .. } | SshAuth::KeyFile { .. } | SshAuth::SavedPassword {}) {
            return Err(super::ssh::AUTH_REQUIRED.into());
        }
        SshPlan::new(&route, &route, policy).map_err(|error| format!("SSH 전달 설정: {error:?}"))?;
        let endpoint = ssh_endpoint(ssh);
        let policy_label = match policy {
            SshServerPolicy::FixedLocal => "",
            SshServerPolicy::ExactRemoteLoopback => "\n승인 전 서버 설정 확인: GatewayPorts no 또는 clientspecified, PermitListen에 표시된 루프백 수신 허용",
            SshServerPolicy::DestinationRestrictedSocks => "\n승인 전 서버 설정 확인: PermitOpen으로 SOCKS 목적지 제한",
        };
        let service = match protocol { Some(Protocol::Rdp) => "\n서비스: RDP", Some(Protocol::Vnc) => "\n서비스: VNC", None => "" };
        let via = match &ssh.transport {
            SshTransport::Ssm(ssm) => format!("\n전송: SSM · {} · {} · {}", ssm.profile, ssm.region, ssm.instance_id),
            SshTransport::Direct {} => String::new(),
        };
        let (prepare, ended) = {
            let mut doc = self.writable_document(epoch)?;
            if !doc.tunnels.is_open(&owner) { return Err(STALE.into()); }
            if doc.approving { return Err(APPROVAL_PENDING.into()); }
            if doc.entries.len() >= LIMIT { return Err("열 수 있는 터널 수를 초과했습니다".into()); }
            doc.approving = true;
            (doc.forward.0, doc.ended.clone())
        };
        // 첫 연결 확인 창은 터널 수와 문서 확인을 통과한 뒤, 승인 대기 상태에서 띄운다.
        // SSH-over-SSM은 핀이 없을 때만 여기서 전달을 열고, 그 접속 계획을 시작에 쓴다.
        let trusted = match &ssh.transport {
            SshTransport::Ssm(_) => ssm_fingerprint(directory, &target, ssh, trust, prepare, &ended),
            SshTransport::Direct {} => host_trust::trusted(directory, ssh, host_trust::Via::Direct,
                &host_trust::keyscan, trust, &ended).map(|fingerprint| (fingerprint, None)),
        };
        let (fingerprint, prepared) = match trusted {
            Ok(trusted) => trusted,
            Err(error) => {
                self.0.lock().unwrap().approving = false;
                return Err(error);
            }
        };
        let accepted = confirm(format!("{endpoint}{via}\n{fingerprint}\n{}{policy_label}{service}", route_label(&route)));
        // 거부하거나 중단하면 잠금을 푼 뒤 접속 계획을 버려 연 전달을 닫는다.
        let mut doc = self.0.lock().unwrap();
        doc.approving = false;
        if doc.destroyed || doc.epoch != epoch || !doc.tunnels.is_open(&owner) { return Err(STALE.into()); }
        doc.ensure_not_closing()?;
        if !accepted? { return Ok(None); }
        let prepared = prepared.map(|launch| launch.into_parts().1);
        let start = doc.tunnels.begin_ssh(owner, directory, route.clone(), &route, approved, policy, prepared)?;
        let id = start.id;
        if start.connection.is_some() {
            // 생성과 핸들 등록을 같은 잠금에서 완료해 문서 종료 뒤 살아남는 자식을 막는다.
            let (id, result) = start.spawn();
            doc.tunnels.finish_start(id, result.map(Forward::Ssh)).map_err(|error| error.to_string())?;
        } else {
            // 핀이 있는 SSH-over-SSM은 시작 기록만 등록하고 응답한다. 전달은 잠금 밖의 작업이 연다.
            let (directory, approved) = (directory.to_owned(), approved.clone());
            let prepare = move |cancel: CancellationToken| async move {
                let launch = tauri::async_runtime::spawn_blocking(move || {
                    let launch = prepare(&directory, &target, &approved.1, &cancel, None)?;
                    // 준비하는 동안 대상이 바뀌었으면 옛 설정으로 연 전달을 잠금 밖에서 버린다.
                    if !with_saved_ssh(&directory, &target, |current| current.as_ref() == Some(&approved))? {
                        return Err("승인된 SSH 접속 설정이 변경되었습니다".to_owned());
                    }
                    Ok(launch)
                }).await.map_err(|_| "SSM 전달 준비 작업을 완료할 수 없습니다".to_owned())??;
                let mut start = start;
                start.connection = Some(launch.into_parts().1);
                Ok(move || start.spawn().1)
            };
            if let Err(error) = start_ssm_worker(Arc::downgrade(&self.0), epoch, id, prepare) {
                doc.tunnels.finish_start(id, Err(format!("SSM 시작 작업: {error}"))).map_err(|error| error.to_string())?;
            }
        }
        doc.entries.insert(id, Entry { endpoint, protocol });
        doc.tabs.get_mut(handle).unwrap().ids.push(id);
        Ok(Some(id.0.to_string()))
    }

    /// 저장된 SSM 대상 또는 SSM 경로를 쓰는 원격 화면 프로필에서만 공식 포트 전달을 시작한다.
    /// 승인 후에는 시작 기록만 등록하고 응답한다. 자격 확인·노드 조회·실행은 작업자에서 이어진다.
    fn start_ssm(&self, epoch: u64, directory: &Path, handle: &str, (target, owner, saved): (String, Owner, Arc<SavedRoute>),
                 request: PortRequest, confirm: impl FnOnce(String) -> Result<bool, String>) -> Result<Option<String>, String> {
        let PortRequest::Ssm { listen, port, host, protocol } = request else { unreachable!("SSM 요청 필요") };
        let SavedRoute::Ssm(ssm) = saved.as_ref() else {
            return Err("저장된 SSM 대상이 필요합니다".into());
        };
        match &ssm.desktop {
            Some(desktop) if protocol != Some(desktop.protocol) || port != desktop.port || host != desktop.host => {
                return Err("저장된 원격 화면 경로와 전달 요청이 일치하지 않습니다".into());
            }
            None if protocol == Some(Protocol::Vnc) && host.is_some() => {
                return Err("VNC SSM 터널은 노드 자신의 서비스만 지원합니다".into());
            }
            _ => {}
        }
        // 이 플랫폼은 SSM 플러그인이 받아들인 소켓의 소유 프로세스를 확인할 수 없어 화면 소켓을 인계하지 않는다.
        if cfg!(target_os = "macos") && protocol.is_some() {
            return Err("macOS에서는 SSM 경로의 RDP·VNC를 지원하지 않습니다".into());
        }
        let route = Route::Ssm { listen: std::net::SocketAddr::from(([127, 0, 0, 1], local_listen(listen)?)), node: ssm.target.instance_id.clone(), port, host };
        let plan = ForwardPlan::new(&route, &ssm.target)?;
        let endpoint = format!("{} · {} · {}", ssm.target.profile, ssm.target.region, ssm.target.instance_id);
        let service = match protocol { Some(Protocol::Rdp) => "\n서비스: RDP", Some(Protocol::Vnc) => "\n서비스: VNC", None => "" };
        {
            let mut doc = self.writable_document(epoch)?;
            if !doc.tunnels.is_open(&owner) { return Err(STALE.into()); }
            if doc.approving { return Err(APPROVAL_PENDING.into()); }
            if doc.entries.len() >= LIMIT { return Err("열 수 있는 터널 수를 초과했습니다".into()); }
            doc.approving = true;
        }
        let accepted = confirm(format!("{}\n문서: {}\n매개변수: {}\n{}{service}",
            describe_route(&saved, directory), plan.document(), plan.parameters(), route_label(&route)));
        let mut doc = self.0.lock().unwrap();
        doc.approving = false;
        if doc.destroyed || doc.epoch != epoch || !doc.tunnels.is_open(&owner) { return Err(STALE.into()); }
        doc.ensure_not_closing()?;
        if !accepted? { return Ok(None); }
        // 승인한 기록이 저장 파일의 현재 값과 같을 때만 시작한다.
        if with_saved_route(directory, &target, |current| current.as_ref() == Some(saved.as_ref()))? != true {
            return Err("승인된 SSM 대상 설정이 변경되었습니다".into());
        }
        let plan = plan.expect_account(tested_account(directory, &target)?);
        let id = doc.tunnels.begin(owner, route).ok_or(STALE)?;
        doc.entries.insert(id, Entry { endpoint, protocol });
        doc.tabs.get_mut(handle).unwrap().ids.push(id);
        let prepare = move |cancel: CancellationToken| async move {
            super::ssm::prepare(plan, &cancel).await.map(|prepared| move || prepared.spawn())
        };
        if let Err(error) = start_ssm_worker(Arc::downgrade(&self.0), epoch, id, prepare) {
            doc.tunnels.finish_start(id, Err(format!("SSM 시작 작업: {error}"))).map_err(|error| error.to_string())?;
        }
        Ok(Some(id.0.to_string()))
    }

    // 승인 전에는 기록만 확인하고, 전송 상태 갱신과 소켓 발급은 승인 후에 한다.
    pub(crate) fn preflight_desktop(&self, epoch: u64, source: (&str, &str), target: &str,
                                    destination: &Destination, protocol: Protocol) -> Result<(), String> {
        let (handle, id) = source;
        let id = TunnelId(id.parse().map_err(|_| "터널 ID가 올바르지 않습니다")?);
        let doc = self.writable_document(epoch)?;
        let tab = doc.tabs.get(handle).filter(|tab| doc.tunnels.is_open(&tab.owner)).ok_or(STALE)?;
        if tab.target != target { return Err("승인된 터널 대상이 일치하지 않습니다".into()); }
        if !tab.ids.contains(&id) { return Err("이 탭이 소유한 터널이 아닙니다".into()); }
        if doc.entries.get(&id).ok_or(STALE)?.protocol != Some(protocol) {
            return Err("승인된 터널 서비스가 일치하지 않습니다".into());
        }
        let route = doc.tunnels.entries.get(&id).filter(|route| route.owners.contains(&tab.owner))
            .ok_or("이 탭이 소유한 터널이 아닙니다")?;
        if !matches!(route.state, State::Ready) { return Err("터널 수신이 준비되지 않았습니다".into()); }
        desktop_listener(&route.route, target, destination)?;
        route.transport.as_ref().ok_or(STALE)?;
        Ok(())
    }

    /// 네이티브 승인과 문서 검증을 마친 그래픽 작업에만 연결 소켓을 인계한다.
    #[allow(dead_code, reason = "R02·R03의 네이티브 세션에서 사용")]
    pub(crate) fn open_desktop<'c>(&self, epoch: u64, directory: &Path, source: (&str, &str),
                               target: &str, destination: &Destination, protocol: Protocol,
                               confirmed: impl Into<Confirmed<'c>>) -> Result<DesktopLease, String> {
        let confirmed = confirmed.into();
        let (handle, id) = source;
        let id = TunnelId(id.parse().map_err(|_| "터널 ID가 올바르지 않습니다")?);
        let mut doc = self.writable_document(epoch)?;
        let Document { tabs, entries, tunnels, .. } = &mut *doc;
        let tab = tabs.get(handle).filter(|tab| tunnels.is_open(&tab.owner)).ok_or(STALE)?;
        let approved = Some(&tab.saved).filter(|_| tab.target == target).ok_or("승인된 터널 대상이 일치하지 않습니다")?;
        if !tab.ids.contains(&id) { return Err("이 탭이 소유한 터널이 아닙니다".into()); }
        let service = entries.get(&id).ok_or(STALE)?.protocol;
        let document = Arc::downgrade(&self.0);
        // 읽기 잠금을 소켓 검증과 등록까지 유지해 저장 설정 변경과 발급을 직렬화한다.
        with_saved_route(directory, target, |current| {
            let changed = confirmed != Confirmed::from(approved.as_ref()) || current.as_ref() != Some(approved.as_ref());
            match approved.as_ref() {
                SavedRoute::Ssh((_, ssh)) if changed || !matches!(ssh.transport, SshTransport::Direct {}) =>
                    return Err("승인된 SSH 접속 설정이 변경되었습니다".into()),
                SavedRoute::Ssm(_) if changed => return Err("승인된 SSM 대상 설정이 변경되었습니다".into()),
                _ => {}
            }
            if service != Some(protocol) { return Err("승인된 터널 서비스가 일치하지 않습니다".into()); }
            let view = tunnels.observe(id, &tab.owner).ok_or("이 탭이 소유한 터널이 아닙니다")?;
            if !matches!(view.state, State::Ready) { return Err("터널 수신이 준비되지 않았습니다".into()); }
            let address = desktop_listener(view.route, target, destination)?;
            let route = tunnels.entries.get_mut(&id).ok_or(STALE)?;
            let stream = route.transport.as_mut().ok_or(STALE)?.open_stream(address)?;
            if route.desktop_loss.is_none() {
                let loss = CancellationToken::new();
                watch_desktop_route(document.clone(), epoch, id, loss.clone()).map_err(|error| format!("{} 터널 상태 감시: {error}", route_kind(approved)))?;
                route.desktop_loss = Some(loss);
            }
            let loss = route.desktop_loss.as_ref().unwrap().child_token();
            let owner = tunnels.retain_desktop(id, &tab.owner).ok_or(STALE)?;
            Ok(DesktopLease { document, epoch, id, owner: Some(owner), target: target.into(), route: approved.clone(),
                destination: destination.clone(), protocol, stream: Some(stream), loss })
        })?
    }

    fn snapshot(&self, epoch: u64, handle: &str) -> Result<Vec<Status>, String> {
        let mut doc = self.document(epoch)?;
        let Document { tabs, tunnels, entries, .. } = &mut *doc;
        let tab = tabs.get(handle).ok_or(STALE)?;
        Ok(tab.ids.iter().filter_map(|id| {
            let view = tunnels.observe(*id, &tab.owner)?;
            let mut owners: Vec<_> = view.owners.iter().filter_map(|owner| tabs.get(&owner.tab))
                .map(|tab| tab.label.clone()).collect();
            owners.sort_unstable();
            let ssm = !matches!(tab.saved.as_ref(), SavedRoute::Ssh((_, ssh)) if matches!(ssh.transport, SshTransport::Direct {}));
            Some(Status { ssm, ..status(view, owners, entries.get(id)?, &tab.target) })
        }).collect())
    }

    fn share(&self, epoch: u64, handle: &str, to: &str, id: TunnelId) -> Result<(), String> {
        let mut doc = self.writable_document(epoch)?;
        let from = doc.tabs.get(handle).ok_or(STALE)?;
        let recipient = doc.tabs.get(to).ok_or(STALE)?;
        if from.target != recipient.target || from.saved != recipient.saved { return Err("같은 저장 대상의 탭에만 터널을 공유할 수 있습니다".into()); }
        let (owner, recipient) = (from.owner.clone(), recipient.owner.clone());
        if !doc.tunnels.share(id, &owner, recipient) { return Err("공유할 수 있는 터널이 없습니다".into()); }
        let ids = &mut doc.tabs.get_mut(to).unwrap().ids;
        if !ids.contains(&id) { ids.push(id); }
        Ok(())
    }

    fn close(&self, epoch: u64, handle: &str) -> Result<(), String> {
        let mut doc = self.writable_document(epoch)?;
        let Some(tab) = doc.tabs.get(handle) else { return Ok(()) };
        let owner = tab.owner.clone();
        let ids = tab.ids.clone();
        let failures = doc.tunnels.close_tab(&owner);
        for (id, _) in failures {
            doc.tunnels.retry_cleanup(id).map_err(|error| format!("터널 종료 확인 불가: {error}"))?;
        }
        for id in ids {
            if !doc.tunnels.entries.contains_key(&id) {
                if doc.tunnels.desktop_cleanup_error(id, &owner.window).is_none() {
                    doc.tunnels.retry_cleanup(id).map_err(|error| format!("터널 종료 확인 불가: {error}"))?;
                }
                doc.entries.remove(&id);
            }
        }
        doc.tabs.remove(handle);
        Ok(())
    }
}

/// 상태 문구에는 포트 충돌을 짧게 보인다.
// shortcut: 전달 계층의 충돌 문구를 문자열로 알아본다. 충돌 종류를 상태 값으로 넘기게 되면 그 값으로 바꾼다.
fn saved_error(reason: &str) -> String {
    if reason.contains("수신 주소 사용 중") { "포트 사용 중".into() } else { reason.into() }
}

/// 저장할 때 띄우는 승인 창의 본문이다. SSH 서버 키가 등록되지 않았으면 `trust` 창으로 먼저 고정한다.
fn describe_saved(directory: &Path, saved: &super::saved::Saved, route: &SavedRoute,
                  trust: Option<&Confirm>, prepare: PrepareSsh, cancel: &CancellationToken) -> Result<String, String> {
    let listen = std::net::SocketAddr::from(([127, 0, 0, 1], saved.local_port));
    match route {
        SavedRoute::Ssh((_, ssh)) => {
            let forward = Route::SshLocal { server: saved.target_id.clone(), listen,
                destination: Destination { host: saved.host.clone(), port: saved.remote_port } };
            SshPlan::new(&forward, &forward, SshServerPolicy::FixedLocal).map_err(|error| format!("SSH 전달 설정: {error:?}"))?;
            // SSH-over-SSM은 핀이 없을 때만 전달을 열어 키를 고정하고, 계획을 버려 전달을 닫는다.
            let fingerprint = match &ssh.transport {
                SshTransport::Ssm(_) => ssm_fingerprint(directory, &saved.target_id, ssh, trust, prepare, cancel)?.0,
                SshTransport::Direct {} => host_trust::trusted(directory, ssh, host_trust::Via::Direct,
                    &host_trust::keyscan, trust, cancel)?,
            };
            Ok(format!("{}\n{fingerprint}\n{}", ssh_endpoint(ssh), route_label(&forward)))
        }
        SavedRoute::Ssm(ssm) => {
            let forward = Route::Ssm { listen, node: ssm.target.instance_id.clone(), port: saved.remote_port, host: ssm_host(&saved.host) };
            let plan = ForwardPlan::new(&forward, &ssm.target)?;
            Ok(format!("{}\n문서: {}\n매개변수: {}\n{}", describe_route(route, directory), plan.document(), plan.parameters(), route_label(&forward)))
        }
    }
}

impl TunnelTabs {
    /// 저장 터널의 합성 탭에 시작 중이거나 수신 중인 터널이 있는지 본다.
    fn saved_running(&self, epoch: u64, id: &str) -> Result<bool, String> {
        let mut doc = self.document(epoch)?;
        let Document { tabs, tunnels, .. } = &mut *doc;
        let Some(tab) = tabs.get(&saved_handle(id)) else { return Ok(false) };
        Ok(tab.ids.iter().any(|id| tunnels.observe(*id, &tab.owner)
            .is_some_and(|view| matches!(view.state, State::Starting | State::Ready))))
    }

    fn saved_list(&self, epoch: u64, directory: &Path) -> Result<Vec<SavedStatus>, String> {
        let list = super::saved::load(directory)?;
        let mut doc = self.document(epoch)?;
        let Document { tabs, tunnels, saved: ends, .. } = &mut *doc;
        Ok(list.into_iter().map(|saved| {
            let view = tabs.get(&saved_handle(&saved.id))
                .and_then(|tab| tab.ids.last().and_then(|id| tunnels.observe(*id, &tab.owner)));
            let (state, error) = match (view.map(|view| view.state), ends.get(&saved.id)) {
                (Some(State::Starting), _) => ("starting", None),
                (Some(State::Ready), _) => ("ready", None),
                (Some(State::Failed(end) | State::Disconnected(end)), _) => ("failed", Some(saved_error(&end.reason))),
                (None, Some(SavedEnd::Approval)) => ("approval", None),
                (None, Some(SavedEnd::Missing)) => ("missing", None),
                (None, Some(SavedEnd::Failed(error))) => ("failed", Some(saved_error(error))),
                (None, None) => ("stopped", None),
            };
            SavedStatus { saved, state, error }
        }).collect())
    }

    /// 지문이 저장할 때 승인한 값과 같을 때만 확인 창 없이 시작한다. 다르면 시작하지 않고 `승인 필요`로 둔다.
    fn start_saved(&self, epoch: u64, directory: &Path, saved: &super::saved::Saved) -> Result<(), String> {
        if self.saved_running(epoch, &saved.id)? { return Ok(()); }
        let handle = saved_handle(&saved.id);
        // 끝난 이전 시도는 닫고 새로 시작한다.
        self.close(epoch, &handle)?;
        let end = self.begin_saved(epoch, directory, saved, &handle).err();
        if end.is_some() { let _ = self.close(epoch, &handle); }
        let mut doc = self.writable_document(epoch)?;
        match end {
            Some(end) => doc.saved.insert(saved.id.clone(), end),
            None => doc.saved.remove(&saved.id),
        };
        Ok(())
    }

    fn begin_saved(&self, epoch: u64, directory: &Path, saved: &super::saved::Saved, handle: &str) -> Result<(), SavedEnd> {
        let route = with_saved_route(directory, &saved.target_id, |route| route).map_err(SavedEnd::Failed)?
            .ok_or(SavedEnd::Missing)?;
        let request = saved_request(saved, &route).map_err(SavedEnd::Failed)?;
        if super::saved::approval(directory, saved, &route).map_err(SavedEnd::Failed)? != saved.approval {
            return Err(SavedEnd::Approval);
        }
        self.open_as(epoch, handle.into(), saved.target_id.clone(), Arc::new(route), "저장 터널".into()).map_err(SavedEnd::Failed)?;
        // 승인은 저장할 때 받았다. 승인 표시와 문서 검사는 일반 시작과 같은 흐름을 거친다.
        self.start_trusting(epoch, directory, handle, request, None, |_| Ok(true)).map_err(SavedEnd::Failed)?;
        Ok(())
    }

    fn stop_saved(&self, epoch: u64, id: &str) -> Result<(), String> {
        self.close(epoch, &saved_handle(id))?;
        self.writable_document(epoch)?.saved.remove(id);
        Ok(())
    }

    fn start_saved_id(&self, epoch: u64, directory: &Path, id: &str) -> Result<(), String> {
        let saved = super::saved::load(directory)?.into_iter().find(|saved| saved.id == id).ok_or(SAVED_MISSING)?;
        self.start_saved(epoch, directory, &saved)
    }

    fn delete_saved(&self, epoch: u64, directory: &Path, id: &str) -> Result<(), String> {
        self.stop_saved(epoch, id)?;
        super::saved::modify(directory, |tunnels| {
            tunnels.retain(|saved| saved.id != id);
            Ok(())
        })
    }

    /// 문서마다 한 번만 자동 시작한다. 페이지를 다시 읽으면 새 문서에서 다시 시작한다.
    fn autostart(&self, epoch: u64, directory: &Path) -> Result<(), String> {
        {
            let mut doc = self.writable_document(epoch)?;
            if doc.autostarted { return Ok(()); }
            doc.autostarted = true;
        }
        for saved in super::saved::load(directory)?.into_iter().filter(|saved| saved.auto_start) {
            self.start_saved(epoch, directory, &saved)?;
        }
        Ok(())
    }

    /// 새 터널이거나 지문 요소가 바뀐 수정이면 네이티브 승인 창을 한 번 띄우고 그 지문을 저장한다.
    /// 취소하면 `None`이다.
    fn save_saved(&self, epoch: u64, directory: &Path, draft: SavedDraft, trust: Option<&Confirm>,
                  confirm: impl FnOnce(String) -> Result<bool, String>) -> Result<Option<super::saved::Saved>, String> {
        let SavedDraft { id, target_id, host, remote_port, local_port, auto_start } = draft;
        super::saved::valid_fields(&target_id, &host, remote_port, local_port)?;
        let previous = match &id {
            Some(id) => {
                if self.saved_running(epoch, id)? { return Err(SAVED_RUNNING.into()); }
                Some(super::saved::load(directory)?.into_iter().find(|saved| saved.id == *id).ok_or(SAVED_MISSING)?)
            }
            None => None,
        };
        let route = with_saved_route(directory, &target_id, |route| route)?.ok_or(SAVED_ROUTE)?;
        let mut saved = super::saved::Saved { id: id.clone().unwrap_or_default(), target_id, host, remote_port, local_port, auto_start, approval: String::new() };
        saved_request(&saved, &route)?;
        let (prepare, ended) = {
            let mut doc = self.writable_document(epoch)?;
            if doc.approving { return Err(APPROVAL_PENDING.into()); }
            doc.approving = true;
            (doc.forward.0, doc.ended.clone())
        };
        let accepted = describe_saved(directory, &saved, &route, trust, prepare, &ended).and_then(|description| {
            saved.approval = super::saved::approval(directory, &saved, &route)?;
            // 자동 시작만 바꾼 수정은 지문이 같아 다시 묻지 않는다.
            if previous.as_ref().is_some_and(|previous| previous.approval == saved.approval) { return Ok(true); }
            confirm(description)
        });
        {
            let mut doc = self.0.lock().unwrap();
            doc.approving = false;
            if doc.destroyed || doc.epoch != epoch { return Err(STALE.into()); }
            doc.ensure_not_closing()?;
        }
        if !accepted? { return Ok(None); }
        if let Some(id) = &id && self.saved_running(epoch, id)? { return Err(SAVED_RUNNING.into()); }
        if id.is_none() { saved.id = random_id().map_err(|_| "터널 ID를 발급할 수 없습니다")?; }
        super::saved::modify(directory, |tunnels| {
            match tunnels.iter_mut().find(|current| current.id == saved.id) {
                Some(current) => *current = saved.clone(),
                None if id.is_none() => tunnels.push(saved.clone()),
                None => return Err(SAVED_MISSING.into()),
            }
            Ok(())
        })?;
        // 바뀐 값과 맞지 않는 이전 시도는 지운다.
        self.stop_saved(epoch, &saved.id)?;
        Ok(Some(saved))
    }
}

// SSM 준비 작업(순수 SSM과 SSH-over-SSM의 전달)은 등록부 잠금 밖에서 실행한다. 탭이 닫히면 준비를 취소하고 자식을 만들지 않는다.
// `prepare`는 취소 토큰을 받아 자식 생성 함수를 돌려준다. 생성 함수는 같은 시작 기록이 살아 있을 때만 잠금 안에서 호출한다.
fn start_ssm_worker<F, S, C>(document: Weak<Mutex<Document>>, epoch: u64, id: TunnelId,
                          prepare: impl FnOnce(CancellationToken) -> F + Send + 'static) -> std::io::Result<thread::JoinHandle<()>>
where
    F: std::future::Future<Output = Result<S, String>>,
    S: FnOnce() -> Result<C, String>,
    C: Into<Forward>,
{
    thread::Builder::new().name("ssm-forward-start".into()).spawn(move || {
        let live = || document.upgrade().is_some_and(|document| document.lock().unwrap().starting(epoch, id));
        let cancel = CancellationToken::new();
        let prepared = tauri::async_runtime::block_on(async {
            let prepare = prepare(cancel.clone());
            tokio::pin!(prepare);
            loop {
                tokio::select! {
                    result = &mut prepare => break result,
                    () = tokio::time::sleep(Duration::from_millis(200)) => if !live() { cancel.cancel(); },
                }
            }
        });
        let Some(document) = document.upgrade() else { return };
        let mut doc = document.lock().unwrap();
        if !doc.starting(epoch, id) { return; }
        // 생성과 핸들 등록을 같은 잠금에서 완료해 문서 종료 뒤 살아남는 자식을 막는다.
        let result = prepared.and_then(|spawn| spawn()).map(Into::into);
        if let Err(error) = doc.tunnels.finish_start(id, result) {
            eprintln!("SSM 터널 종료 확인 불가: {error}");
        }
    })
}

pub(crate) fn handles(command: &str) -> bool {
    matches!(command, OPEN | START | STATUS | SHARE | CLOSE
        | SAVED_LIST | SAVED_SAVE | SAVED_DELETE | SAVED_START | SAVED_STOP | SAVED_AUTOSTART)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedArg { id: String }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SavedDraft { id: Option<String>, target_id: String, host: String, remote_port: u16, local_port: u16, auto_start: bool }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSave { tunnel: SavedDraft }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Open { target: String, label: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start { tab: String, request: PortRequest }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TabArg { tab: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Share { tab: String, to: String, id: String }

fn job<T: Serialize + Send + 'static>(invoke: Invoke, work: impl FnOnce(Webview, u64) -> Result<T, String> + Send + 'static) {
    let caller = invoke.message.webview_ref().clone();
    let epoch = caller.state::<TunnelTabs>().epoch();
    invoke.resolver.respond_async(async move {
        tauri::async_runtime::spawn_blocking(move || work(caller, epoch)).await
            .map_err(|_| tauri::ipc::InvokeError::from("터널 작업을 완료할 수 없습니다"))?
            .map_err(tauri::ipc::InvokeError::from)
    });
}

pub(crate) fn dispatch(invoke: Invoke) {
    let caller = invoke.message.webview_ref();
    if invoke.acl.is_none() || caller.label() != "main" || caller.window_ref().label() != "main" {
        invoke.resolver.reject("앱의 로컬 기본 창에서만 터널을 사용할 수 있습니다");
        return;
    }
    let InvokeBody::Json(body) = invoke.message.payload() else {
        invoke.resolver.reject("터널 요청 형식이 올바르지 않습니다");
        return;
    };
    macro_rules! parse {
        ($ty:ty) => { match <$ty>::deserialize(body) {
            Ok(value) => value,
            Err(_) => { invoke.resolver.reject("터널 요청 형식이 올바르지 않습니다"); return; }
        } };
    }
    match invoke.message.command() {
        OPEN => {
            let Open { target, label } = parse!(Open);
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                caller.state::<TunnelTabs>().open(epoch, &directory, target, label)
            });
        }
        START => {
            let Start { tab, request } = parse!(Start);
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                let trust = caller.app_handle().get_webview_window(caller.label()).map(crate::ssh::registration::host_key_trust);
                caller.state::<TunnelTabs>().start_trusting(epoch, &directory, &tab, request, trust.as_ref(),
                    |description| confirm_tunnel(&caller.window(), description))
            });
        }
        STATUS => {
            let TabArg { tab } = parse!(TabArg);
            job(invoke, move |caller, epoch| caller.state::<TunnelTabs>().snapshot(epoch, &tab));
        }
        SHARE => {
            let Share { tab, to, id } = parse!(Share);
            job(invoke, move |caller, epoch| caller.state::<TunnelTabs>().share(epoch, &tab, &to,
                TunnelId(id.parse().map_err(|_| "터널 ID가 올바르지 않습니다")?)));
        }
        CLOSE => {
            let TabArg { tab } = parse!(TabArg);
            job(invoke, move |caller, epoch| caller.state::<TunnelTabs>().close(epoch, &tab));
        }
        SAVED_LIST => {
            let NoArgs {} = parse!(NoArgs);
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                caller.state::<TunnelTabs>().saved_list(epoch, &directory)
            });
        }
        SAVED_AUTOSTART => {
            let NoArgs {} = parse!(NoArgs);
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                caller.state::<TunnelTabs>().autostart(epoch, &directory)
            });
        }
        SAVED_SAVE => {
            let SavedSave { tunnel } = parse!(SavedSave);
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                let trust = caller.app_handle().get_webview_window(caller.label()).map(crate::ssh::registration::host_key_trust);
                caller.state::<TunnelTabs>().save_saved(epoch, &directory, tunnel, trust.as_ref(),
                    |description| confirm_tunnel(&caller.window(), description))
            });
        }
        SAVED_DELETE | SAVED_START | SAVED_STOP => {
            let SavedArg { id } = parse!(SavedArg);
            if !super::saved::valid_id(&id) {
                invoke.resolver.reject("터널 요청 형식이 올바르지 않습니다");
                return;
            }
            let command = invoke.message.command().to_owned();
            job(invoke, move |caller, epoch| {
                let directory = caller.path().app_config_dir().map_err(|error| error.to_string())?;
                let tabs = caller.state::<TunnelTabs>();
                match command.as_str() {
                    SAVED_DELETE => tabs.delete_saved(epoch, &directory, &id),
                    SAVED_START => tabs.start_saved_id(epoch, &directory, &id),
                    _ => tabs.stop_saved(epoch, &id),
                }
            });
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::rdp_test_lease;
