use std::ffi::CStr;

use gtk::{Dialog, DialogFlags, Entry, InputPurpose, Label, ResponseType, glib::translate::ToGlibPtr, prelude::*};
use tokio::sync::{oneshot, watch};
use zeroize::Zeroizing;

use super::super::{KeyAccessError, encode_payload};
use crate::desktop_dialog::PromptSpec;

/// 입력 칸이 하나면 그 값을, 둘이면 S3 키 형식(첫 값, LF, 둘째 값)을 돌려준다.
pub(crate) async fn prompt<R: tauri::Runtime>(
    window: tauri::Window<R>,
    spec: &'static PromptSpec,
    description: String,
    mut closed: watch::Receiver<bool>,
) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    if !(1..=2).contains(&spec.labels.len()) {
        return Err(KeyAccessError::Invalid);
    }
    let owner = window.clone();
    let (mut answer, result) = oneshot::channel();
    window.run_on_main_thread(move || {
        let Ok(parent) = owner.gtk_window() else { return; };
        gtk::glib::MainContext::default().spawn_local(async move {
            if *closed.borrow() || answer.is_closed() {
                let _ = answer.send(Err(KeyAccessError::Cancelled));
                return;
            }
            let dialog = Dialog::with_buttons(
                Some(spec.title), Some(&parent),
                DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
                &[("취소", ResponseType::Cancel), ("등록", ResponseType::Accept)],
            );
            dialog.set_default_response(ResponseType::Cancel);
            let entries: Vec<Entry> = spec.labels.iter().map(|_| masked_entry()).collect();
            let area = dialog.content_area();
            let details = Label::new(Some(&description));
            details.set_line_wrap(true);
            details.set_max_width_chars(72);
            area.add(&details);
            for (name, entry) in spec.labels.iter().zip(&entries) {
                let label = Label::with_mnemonic(name);
                label.set_mnemonic_widget(Some(entry));
                area.add(&label);
                area.add(entry);
            }
            dialog.show_all();
            let response = tokio::select! {
                biased;
                _ = closed.wait_for(|value| *value) => ResponseType::Cancel,
                _ = answer.closed() => ResponseType::Cancel,
                response = dialog.run_future() => response,
            };
            let payload = if response == ResponseType::Accept && !*closed.borrow() {
                let buffers: Vec<_> = entries.iter().map(|entry| entry.buffer()).collect();
                // GTK가 보관한 문자열은 인코더 호출 동안만 빌린다.
                unsafe {
                    let fields: Vec<_> = buffers.iter()
                        .map(|buffer| CStr::from_ptr(gtk::ffi::gtk_entry_buffer_get_text(buffer.to_glib_none().0)).to_str())
                        .collect();
                    encode(spec, &fields)
                }
            } else {
                Err(KeyAccessError::Cancelled)
            };
            for entry in &entries {
                entry.set_text("");
            }
            dialog.close();
            let _ = answer.send(payload);
        });
    }).map_err(|_| KeyAccessError::Unavailable)?;
    result.await.map_err(|_| KeyAccessError::Unavailable)?
}

fn encode(spec: &PromptSpec, fields: &[Result<&str, std::str::Utf8Error>]) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    let fields: Vec<&str> = fields.iter().map(|field| field.ok()).collect::<Option<_>>().ok_or(KeyAccessError::Invalid)?;
    if fields.iter().any(|field| spec.encode(field).is_none()) {
        return Err(KeyAccessError::Invalid);
    }
    match fields[..] {
        [only] => spec.encode(only).ok_or(KeyAccessError::Invalid),
        [access, secret] => encode_payload(access, secret),
        _ => Err(KeyAccessError::Invalid),
    }
}

fn masked_entry() -> Entry {
    let entry = Entry::new();
    entry.set_visibility(false);
    entry.set_input_purpose(InputPurpose::Password);
    entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
    entry
}
