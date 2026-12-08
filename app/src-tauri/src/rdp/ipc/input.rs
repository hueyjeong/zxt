use std::collections::BTreeSet;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::{rdp::{Channels, Error, Input, InputHandle, MouseButton, Pointer, SessionId, clipboard::Offer}, shell_files};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Command {
    sequence: u64,
    epoch: u64,
    display_generation: u64,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    Active { active: bool },
    Key { code: u8, extended: bool, down: bool },
    /// IME가 확정한 글자 하나다.
    Unicode { text: String },
    Pointer { x: u16, y: u16, buttons: u8 },
    Release,
    Copy,
    Paste { text: String },
    /// Ctrl+V 직전에 로컬 클립보드를 알린다. 파일이 있으면 파일을, 없으면 `text`를 알린다.
    Offer { text: Option<String> },
    /// 화면에 놓은 파일을 알린 뒤 원격으로 Ctrl+V를 보낸다.
    Drop { token: String },
    Resize { width: u16, height: u16, scale: u32 },
}

#[derive(Default)]
pub(super) struct Controls {
    pub started: bool,
    sequence: u64,
    epoch: u64,
    active: bool,
    display_generation: u64,
    display: Option<(SessionId, InputHandle, (u16, u16))>,
    channels: Channels,
    keys: BTreeSet<(u8, bool)>,
    pointer: (u16, u16, u8),
    copy: Option<u64>,
}

const BUTTONS: [MouseButton; 3] = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
const CTRL: u8 = 0x1D;
const V: u8 = 0x2F;

/// 로컬 경로를 하위 항목까지 펼친다. 디스크를 읽으므로 블로킹 작업으로 돌린다.
async fn local_tree(paths: Vec<std::path::PathBuf>) -> Result<Vec<shell_files::LocalItem>, Error> {
    tokio::task::spawn_blocking(move || shell_files::local_tree(&paths)).await.map_err(|_| Error::LocalFiles)?.map_err(|_| Error::LocalFiles)
}

impl Controls {
    pub(super) fn display(&mut self, id: SessionId, handle: InputHandle, size: (u16, u16), generation: u64) {
        self.display_generation = generation;
        self.active = false;
        self.pointer.0 = self.pointer.0.min(size.0 - 1);
        self.pointer.1 = self.pointer.1.min(size.1 - 1);
        self.display = Some((id, handle, size));
    }

    pub(super) fn channels(&mut self, channels: Channels) { self.channels = channels; }
    pub(super) fn take_copy(&mut self) -> Option<u64> { self.copy.take().filter(|epoch| self.active && *epoch == self.epoch) }

    pub(super) async fn send(&mut self, life: &CancellationToken, command: Command) -> Result<(), Error> {
        if life.is_cancelled() || command.sequence != self.sequence + 1 || command.sequence > super::MAX_SAFE { return Err(Error::Closed); }
        let sequence = command.sequence;
        self.sequence = sequence;
        if command.display_generation == 0 || command.display_generation > self.display_generation { return Err(Error::Closed); }
        if command.display_generation < self.display_generation { return Err(Error::StaleDisplay); }
        let result = async {
            if let Action::Active { active } = command.action {
                if command.epoch <= self.epoch || command.epoch > super::MAX_SAFE { return Err(Error::Closed); }
                // 해제가 busy로 끝나면 같은 명령을 다시 받을 수 있게 상태는 해제 뒤에 바꾼다.
                self.release().await?;
                self.active = active;
                self.epoch = command.epoch;
                return Ok(());
            }
            if !self.active || self.epoch != command.epoch { return Err(Error::Closed); }
            let Some((_, _, size)) = self.display else { return Err(Error::Busy); };
            match command.action {
                Action::Active { .. } => unreachable!(),
                Action::Key { code, extended, down } => {
                    if !down && !self.keys.contains(&(code, extended)) { return Ok(()); }
                    self.write(Input::ScanCode { code, extended, released: !down }).await?;
                    if down { self.keys.insert((code, extended)); } else { self.keys.remove(&(code, extended)); }
                }
                Action::Unicode { text } => {
                    let mut characters = text.chars();
                    let (Some(character), None) = (characters.next(), characters.next()) else { return Err(Error::Bounds); };
                    self.write(Input::Unicode(character)).await?;
                }
                Action::Pointer { x, y, buttons } => {
                    if x >= size.0 || y >= size.1 || buttons & !7 != 0 { return Err(Error::Bounds); }
                    let (_, _, previous) = self.pointer;
                    self.write(Input::Pointer { x, y, action: Pointer::Move }).await?;
                    self.pointer.0 = x;
                    self.pointer.1 = y;
                    for (index, button) in BUTTONS.into_iter().enumerate() {
                        let bit = 1 << index;
                        if (previous ^ buttons) & bit != 0 {
                            self.write(Input::Pointer { x, y, action: Pointer::Button { button, pressed: buttons & bit != 0 } }).await?;
                            self.pointer.2 ^= bit;
                        }
                    }
                }
                Action::Release => self.release().await?,
                Action::Copy => {
                    if self.copy.is_some() { return Err(Error::CopyPending); }
                    if !(self.channels.cliprdr_ready && self.channels.remote_clipboard_text) { return Err(Error::ChannelUnavailable); }
                    self.write(Input::ReadClipboardText).await?;
                    self.copy = Some(command.epoch);
                }
                Action::Paste { text } => {
                    if !self.channels.cliprdr_ready { return Err(Error::ChannelUnavailable); }
                    self.write(Input::OfferClipboardText(text)).await?;
                }
                Action::Offer { text } => {
                    if !self.channels.cliprdr_ready { return Err(Error::ChannelUnavailable); }
                    let files = tokio::task::spawn_blocking(shell_files::clipboard_paths).await.map_err(|_| Error::LocalFiles)?;
                    let offer = match files {
                        Ok(Some(paths)) if !paths.is_empty() => Some(Offer::Files(local_tree(paths).await?)),
                        _ => text.filter(|text| !text.is_empty()).map(Offer::Text),
                    };
                    if let Some(offer) = offer { self.write(Input::OfferLocal(offer)).await?; }
                }
                Action::Drop { token } => {
                    if !self.channels.cliprdr_ready { return Err(Error::ChannelUnavailable); }
                    let paths = shell_files::take_dropped(&token).await.map_err(|_| Error::LocalFiles)?;
                    self.write(Input::OfferLocal(Offer::Files(local_tree(paths).await?))).await?;
                    self.paste().await?;
                }
                Action::Resize { width, height, scale } => self.write(Input::Resize { width, height, scale }).await?,
            }
            Ok(())
        };
        let reply = tokio::select! { biased;
            () = life.cancelled() => Err(Error::Closed),
            reply = result => reply,
        };
        // busy는 적용되지 않은 입력이므로 같은 순번의 재전송을 받는다. 이미 보낸 일부 이벤트는 재전송해도 같은 상태가 된다.
        if reply == Err(Error::Busy) { self.sequence = sequence - 1; }
        reply
    }

    async fn write(&self, input: Input) -> Result<(), Error> {
        let (id, handle, _) = self.display.as_ref().ok_or(Error::Busy)?;
        handle.send(*id, Some(self.display_generation), input).await
    }

    /// 원격으로 Ctrl+V를 누르고 뗀다. 사용자가 Ctrl을 누르고 있으면 Ctrl은 건드리지 않는다.
    async fn paste(&self) -> Result<(), Error> {
        let key = |code, released| Input::ScanCode { code, extended: false, released };
        let ctrl = !self.keys.contains(&(CTRL, false));
        if ctrl { self.write(key(CTRL, false)).await?; }
        let pasted = match self.write(key(V, false)).await {
            Ok(()) => self.write(key(V, true)).await,
            error => error,
        };
        // V 전송이 실패해도 Ctrl이 원격에 눌린 채 남지 않게 뗀다.
        if ctrl { let released = self.write(key(CTRL, true)).await; pasted?; released } else { pasted }
    }

    async fn release(&mut self) -> Result<(), Error> {
        while let Some((code, extended)) = self.keys.first().copied() {
            self.write(Input::ScanCode { code, extended, released: true }).await?;
            self.keys.remove(&(code, extended));
        }
        let (x, y, buttons) = self.pointer;
        for (index, button) in BUTTONS.into_iter().enumerate() {
            let bit = 1 << index;
            if buttons & bit != 0 {
                self.write(Input::Pointer { x, y, action: Pointer::Button { button, pressed: false } }).await?;
                self.pointer.2 &= !bit;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn old_display_is_discarded_but_current_coordinates_are_validated() {
        let mut controls = Controls::default();
        let id = SessionId(1);
        let (input, mut commands) = tokio::sync::mpsc::channel(1);
        controls.display(id, InputHandle { id, input }, (640, 480), 2);
        let life = CancellationToken::new();
        let command = |sequence, display_generation, action| Command { sequence, display_generation, epoch: 1, action };
        let pointer = || Action::Pointer { x: 640, y: 0, buttons: 1 };
        assert_eq!(controls.send(&life, command(1, 1, pointer())).await, Err(Error::StaleDisplay));
        assert_eq!(controls.send(&life, command(2, 2, Action::Active { active: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(3, 2, pointer())).await, Err(Error::Bounds));
        assert!(commands.try_recv().is_err());
    }

    /// 세션 작업 대신 정해 둔 결과로 쓰기 명령에 답하고, 받은 명령을 문자열로 남긴다.
    fn scripted(replies: Vec<Result<(), Error>>) -> (Controls, tokio::task::JoinHandle<Vec<String>>) {
        let mut controls = Controls::default();
        let id = SessionId(1);
        let (input, mut commands) = tokio::sync::mpsc::channel(1);
        controls.display(id, InputHandle { id, input }, (640, 480), 1);
        let task = tokio::spawn(async move {
            let mut replies = replies.into_iter();
            let mut log = Vec::new();
            while let Some((_, input, ack)) = commands.recv().await {
                log.push(match input {
                    Input::ScanCode { code, released, .. } => format!("key {code} {}", if released { "up" } else { "down" }),
                    Input::Unicode(character) => format!("unicode {character}"),
                    Input::Pointer { x, y, action: Pointer::Move } => format!("move {x},{y}"),
                    Input::Pointer { action: Pointer::Button { pressed, .. }, .. } => format!("button {}", if pressed { "down" } else { "up" }),
                    _ => "other".into(),
                });
                let _ = ack.send(replies.next().unwrap_or(Ok(())));
            }
            log
        });
        (controls, task)
    }

    fn command(sequence: u64, epoch: u64, action: Action) -> Command {
        Command { sequence, display_generation: 1, epoch, action }
    }

    #[tokio::test]
    async fn pointer_busy_after_move_is_resent_with_the_same_sequence() {
        let (mut controls, log) = scripted(vec![Ok(()), Err(Error::Busy)]);
        let life = CancellationToken::new();
        let press = || Action::Pointer { x: 10, y: 20, buttons: 1 };
        assert_eq!(controls.send(&life, command(1, 1, Action::Active { active: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(2, 1, press())).await, Err(Error::Busy));
        assert_eq!(controls.pointer, (10, 20, 0));
        assert_eq!(controls.send(&life, command(2, 1, press())).await, Ok(()));
        assert_eq!(controls.pointer, (10, 20, 1));
        assert_eq!(controls.send(&life, command(3, 1, press())).await, Ok(()));
        drop(controls);
        assert_eq!(log.await.unwrap(), ["move 10,20", "button down", "move 10,20", "button down", "move 10,20"]);
    }

    #[tokio::test]
    async fn active_busy_during_release_keeps_the_old_epoch_until_resent() {
        let (mut controls, log) = scripted(vec![Ok(()), Err(Error::Busy)]);
        let life = CancellationToken::new();
        let key = |down| Action::Key { code: 0x1e, extended: false, down };
        assert_eq!(controls.send(&life, command(1, 1, Action::Active { active: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(2, 1, key(true))).await, Ok(()));
        assert_eq!(controls.send(&life, command(3, 2, Action::Active { active: false })).await, Err(Error::Busy));
        assert_eq!((controls.epoch, controls.active, controls.keys.len()), (1, true, 1));
        assert_eq!(controls.send(&life, command(3, 2, Action::Active { active: false })).await, Ok(()));
        assert_eq!((controls.epoch, controls.active, controls.keys.len()), (2, false, 0));
        assert_eq!(controls.send(&life, command(4, 2, key(true))).await, Err(Error::Closed));
        drop(controls);
        assert_eq!(log.await.unwrap(), ["key 30 down", "key 30 up", "key 30 up"]);
    }

    #[tokio::test]
    async fn pending_copy_is_reported_without_busy() {
        let (mut controls, _log) = scripted(Vec::new());
        controls.channels(Channels { cliprdr_ready: true, remote_clipboard_text: true, ..Default::default() });
        let life = CancellationToken::new();
        assert_eq!(controls.send(&life, command(1, 1, Action::Active { active: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(2, 1, Action::Copy)).await, Ok(()));
        assert_eq!(controls.send(&life, command(3, 1, Action::Copy)).await, Err(Error::CopyPending));
        assert_eq!(controls.send(&life, command(4, 1, Action::Key { code: 0x1e, extended: false, down: true })).await, Ok(()));
    }
    #[tokio::test]
    async fn offer_sends_local_text_before_the_paste_key_and_drop_paste_presses_ctrl_v() {
        let (mut controls, log) = scripted(Vec::new());
        controls.channels(Channels { cliprdr_ready: true, ..Default::default() });
        let life = CancellationToken::new();
        assert_eq!(controls.send(&life, command(1, 1, Action::Active { active: true })).await, Ok(()));
        // 알림(파일 또는 텍스트) 한 건을 보낸 뒤에 붙여넣기 키가 간다.
        assert_eq!(controls.send(&life, command(2, 1, Action::Offer { text: Some("abc".into()) })).await, Ok(()));
        assert_eq!(controls.send(&life, command(3, 1, Action::Release)).await, Ok(()));
        assert_eq!(controls.send(&life, command(4, 1, Action::Key { code: V, extended: false, down: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(5, 1, Action::Key { code: V, extended: false, down: false })).await, Ok(()));
        controls.paste().await.unwrap();
        assert_eq!(controls.send(&life, command(6, 1, Action::Key { code: CTRL, extended: false, down: true })).await, Ok(()));
        controls.paste().await.unwrap();
        drop(controls);
        assert_eq!(log.await.unwrap(), ["other", "key 47 down", "key 47 up",
            "key 29 down", "key 47 down", "key 47 up", "key 29 up",
            "key 29 down", "key 47 down", "key 47 up"]);
    }

    #[tokio::test]
    async fn unicode_accepts_exactly_one_character_and_keeps_no_pressed_state() {
        let (mut controls, log) = scripted(Vec::new());
        let life = CancellationToken::new();
        let unicode = |text: &str| Action::Unicode { text: text.into() };
        assert_eq!(controls.send(&life, command(1, 1, Action::Active { active: true })).await, Ok(()));
        assert_eq!(controls.send(&life, command(2, 1, unicode("한"))).await, Ok(()));
        assert_eq!(controls.send(&life, command(3, 1, unicode("😀"))).await, Ok(()));
        assert_eq!(controls.send(&life, command(4, 1, unicode("ab"))).await, Err(Error::Bounds));
        assert_eq!(controls.send(&life, command(5, 1, unicode(""))).await, Err(Error::Bounds));
        assert!(controls.keys.is_empty());
        drop(controls);
        assert_eq!(log.await.unwrap(), ["unicode 한", "unicode 😀"]);
    }
}
