use std::{ptr, sync::Arc, time::Duration};

use tauri::WebviewWindow;
use tokio::sync::oneshot;
use windows_sys::Win32::{Foundation::HWND, UI::{Controls::EM_SETLIMITTEXT, WindowsAndMessaging::*}};
use zeroize::Zeroizing;

use tokio_util::sync::CancellationToken;
use super::lifetime::Lifetime;
use crate::desktop_dialog::PromptSpec;

const EDIT: i32 = 100;
const TIMER: usize = 1;
const DIALOG_USER: i32 = (2 * size_of::<isize>()) as i32;
type Secret = Zeroizing<Vec<u8>>;

/// 입력 칸이 하나면 그 값을, 둘이면 첫 값, LF, 둘째 값을 돌려준다.
pub(super) async fn read(
    window: &WebviewWindow, spec: &'static PromptSpec, target: String, life: &Arc<Lifetime>,
    loss: Option<CancellationToken>,
) -> Option<Secret> {
    if !(1..=2).contains(&spec.labels.len()) { return None; }
    let (send, reply) = oneshot::channel();
    let owner = window.clone();
    let life = life.clone();
    window.run_on_main_thread(move || {
        let mut state = Dialog { send, life, loss, spec, password: None };
        if state.revoked() { return; }
        let Ok(hwnd) = owner.hwnd() else { return; };
        let template = template(spec, &target);
        // 템플릿과 콜백 상태는 동기 모달 호출의 반환까지 살아 있다.
        let accepted = unsafe {
            DialogBoxIndirectParamW(ptr::null_mut(), template.0.as_ptr().cast(), hwnd.0.cast(),
                Some(dialog_proc), &mut state as *mut Dialog as isize)
        } == IDOK as isize;
        if accepted && !state.revoked() { let _ = state.send.send(state.password.take()); }
    }).ok()?;
    tokio::time::timeout(Duration::from_secs(60), reply).await.ok()?.ok()?
}

struct Dialog {
    send: oneshot::Sender<Option<Secret>>,
    life: Arc<Lifetime>,
    loss: Option<CancellationToken>,
    spec: &'static PromptSpec,
    password: Option<Secret>,
}

impl Dialog {
    fn revoked(&self) -> bool {
        self.send.is_closed() || self.life.revoked() || self.loss.as_ref().is_some_and(CancellationToken::is_cancelled)
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize {
    // Win32는 WM_INITDIALOG에만 스택 상태 포인터를 전달하고 그 뒤에는 창에 저장한 값을 사용한다.
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(hwnd, DIALOG_USER, lparam);
            let state = &*(lparam as *const Dialog);
            if state.revoked() || SetTimer(hwnd, TIMER, 100, None) == 0 {
                EndDialog(hwnd, IDCANCEL as isize);
            }
            for id in edits(state.spec) {
                // 한도보다 한 글자 더 받아 과다 입력을 잘라 내지 않고 감지한다.
                SendDlgItemMessageW(hwnd, id, EM_SETLIMITTEXT, state.spec.max_len + 1, 0);
            }
            return 1;
        }
        let data = GetWindowLongPtrW(hwnd, DIALOG_USER) as *mut Dialog;
        if data.is_null() { return 0; }
        let command = if msg == WM_COMMAND { (wparam & 0xffff) as i32 } else { 0 };
        let revoked = (*data).revoked();
        let spec = (*data).spec;
        if msg == WM_CLOSE || command == IDCANCEL || (msg == WM_TIMER && wparam == TIMER && revoked) {
            for id in edits(spec) { SetDlgItemTextW(hwnd, id, [0_u16].as_ptr()); }
            EndDialog(hwnd, IDCANCEL as isize);
            return 1;
        }
        if command == IDOK {
            if !revoked {
                let mut fields = Vec::with_capacity(2);
                for id in edits(spec) {
                    let mut wide = Zeroizing::new(vec![0_u16; spec.max_len + 2]);
                    let len = GetDlgItemTextW(hwnd, id, wide.as_mut_ptr(), wide.len() as i32) as usize;
                    fields.push(password_bytes(spec, &wide[..len]));
                }
                (*data).password = join(fields);
            }
            for id in edits(spec) { SetDlgItemTextW(hwnd, id, [0_u16].as_ptr()); }
            EndDialog(hwnd, if (*data).password.is_some() { IDOK } else { IDCANCEL } as isize);
            return 1;
        }
    }
    0
}

fn edits(spec: &PromptSpec) -> impl Iterator<Item = i32> {
    (0..spec.labels.len() as i32).map(|index| EDIT + index)
}

fn password_bytes(spec: &PromptSpec, wide: &[u16]) -> Option<Secret> {
    let mut text = Zeroizing::new(String::with_capacity(wide.len() * 3));
    for scalar in char::decode_utf16(wide.iter().copied()) {
        text.push(scalar.ok()?);
    }
    spec.encode(&text)
}

fn join(fields: Vec<Option<Secret>>) -> Option<Secret> {
    let mut joined = Zeroizing::new(Vec::with_capacity(fields.iter().flatten().map(|field| field.len() + 1).sum()));
    for (index, field) in fields.into_iter().enumerate() {
        if index > 0 { joined.push(b'\n'); }
        joined.extend_from_slice(&field?);
    }
    Some(joined)
}

// 표준 DLGTEMPLATE 헤더와 각 DLGITEMTEMPLATE는 DWORD 경계에 둔다.
#[repr(align(4))]
struct Template([u16; 512]);

fn template(spec: &PromptSpec, target: &str) -> Template {
    let mut out = Template([0; 512]);
    let mut pos = 0;
    let mut words = |values: &[u16]| {
        out.0[pos..pos + values.len()].copy_from_slice(values);
        pos += values.len();
    };
    // 입력 칸이 하나 늘 때마다 이름과 칸 높이만큼 창을 늘린다.
    let fields = spec.labels.len() as u16;
    let extra = 34 * (fields - 1);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    words(&[style as u16, (style >> 16) as u16, 0, 0, 3 + 2 * fields, 0, 0, 270, 106 + extra, 0, 0]);
    let mut text = Vec::with_capacity(320);
    text.extend(spec.title.encode_utf16().chain([0, 9]));
    text.extend("Segoe UI".encode_utf16().chain([0]));
    words(&text);
    let mut item = |style: u32, [x, y, w, h]: [u16; 4], id: i32, class: u16, label: &str| {
        pos += pos % 2;
        let style = style | WS_CHILD | WS_VISIBLE;
        let fixed = [style as u16, (style >> 16) as u16, 0, 0, x, y, w, h, id as u16, 0xffff, class];
        for word in fixed.into_iter().chain(label.encode_utf16()).chain([0, 0]) {
            out.0[pos] = word;
            pos += 1;
        }
    };
    item(0, [8, 8, 254, 32], -1, 0x82, target);
    for ((index, label), id) in spec.labels.iter().enumerate().zip(edits(spec)) {
        let y = 43 + 34 * index as u16;
        item(0, [8, y, 254, 10], -1, 0x82, label);
        item(WS_TABSTOP | WS_BORDER | (ES_PASSWORD | ES_AUTOHSCROLL) as u32, [8, y + 12, 254, 14], id, 0x81, "");
    }
    item(WS_TABSTOP | BS_DEFPUSHBUTTON as u32, [151, 83 + extra, 54, 15], IDOK, 0x80, "인증");
    item(WS_TABSTOP, [208, 83 + extra, 54, 15], IDCANCEL, 0x80, "취소");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::approved::PASSWORD_PROMPT;
    use crate::desktop_dialog::Charset;

    #[test]
    fn vnc_windows_password_bytes_reject_invalid_input_without_truncation() {
        assert_eq!(password_bytes(&PASSWORD_PROMPT, &[0x61, 0xe9]).unwrap().as_slice(), &[0x61, 0xe9]);
        for invalid in [&[][..], &[0], &[0x100], &[0x61; 9], &[0xd800]] {
            assert!(password_bytes(&PASSWORD_PROMPT, invalid).is_none());
        }
    }

    #[test]
    fn utf8_fields_and_two_field_answers_follow_the_prompt_spec() {
        const SPEC: PromptSpec = PromptSpec { title: "t", labels: &["a", "b"], max_len: 4, charset: Charset::Utf8 };
        let wide: Vec<u16> = "한a".encode_utf16().collect();
        assert_eq!(password_bytes(&SPEC, &wide).unwrap().as_slice(), "한a".as_bytes());
        assert!(password_bytes(&SPEC, &"한한".encode_utf16().collect::<Vec<_>>()).is_none());
        let field = |text: &str| Some(Zeroizing::new(text.as_bytes().to_vec()));
        assert_eq!(join(vec![field("id"), field("pw")]).unwrap().as_slice(), b"id\npw");
        assert_eq!(join(vec![field("pw")]).unwrap().as_slice(), b"pw");
        assert!(join(vec![field("id"), None]).is_none());
        assert_eq!(edits(&SPEC).collect::<Vec<_>>(), [EDIT, EDIT + 1]);
    }
}
