use std::{ptr::null_mut, slice};

use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, ERROR_NOT_FOUND, GetLastError},
    Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    },
};
use zeroize::{Zeroize, Zeroizing};

use super::{KeyAccessError, PREFIX, ServiceKey, decode};

mod enrollment;
pub(crate) use enrollment::prompt;

const MAX_FIELD_UNITS: usize = 256;

struct Credential(*mut CREDENTIALW);

impl Drop for Credential {
    fn drop(&mut self) {
        // CredReadW의 호출자 소유 버퍼는 CredFree로 반환한다.
        unsafe {
            let value = &mut *self.0;
            if !value.CredentialBlob.is_null() {
                slice::from_raw_parts_mut(value.CredentialBlob, value.CredentialBlobSize as usize)
                    .zeroize();
            }
            CredFree(self.0.cast());
        }
    }
}

fn read_raw(target: &[u16]) -> Result<Credential, KeyAccessError> {
    let mut credential = null_mut();
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } != 0 {
        return Ok(Credential(credential));
    }
    Err(last_error())
}

fn last_error() -> KeyAccessError {
    match unsafe { GetLastError() } {
        ERROR_NOT_FOUND => KeyAccessError::Missing,
        ERROR_CANCELLED => KeyAccessError::Cancelled,
        _ => KeyAccessError::Unavailable,
    }
}

/// `target`을 그대로 `TargetName`으로 쓴다. `application`은 이름 접두사 확인에만 쓴다.
fn wide_target(application: &str, target: &str) -> Result<Vec<u16>, KeyAccessError> {
    if application.is_empty() || target.strip_prefix(application).is_none_or(str::is_empty)
        || target.len() > 256 || target.chars().any(char::is_control)
    {
        return Err(KeyAccessError::Invalid);
    }
    Ok(target.encode_utf16().chain([0]).collect())
}

impl Credential {
    fn blob(&self) -> Result<&[u8], KeyAccessError> {
        let value = unsafe { &*self.0 };
        if value.CredentialBlob.is_null() {
            return Err(KeyAccessError::Invalid);
        }
        Ok(unsafe {
            slice::from_raw_parts(value.CredentialBlob, value.CredentialBlobSize as usize)
        })
    }
}

pub(super) fn read(target: &str) -> Result<ServiceKey, KeyAccessError> {
    decode(&read_bytes(PREFIX, target)?)
}

pub(crate) fn write_new(
    target: &str, label: &str, payload: &mut [u8], claim: impl FnOnce() -> Result<(), KeyAccessError>,
) -> Result<(), KeyAccessError> {
    if !valid_payload(payload) {
        return Err(KeyAccessError::Invalid);
    }
    write_bytes(PREFIX, target, label, payload, claim)
}

pub(crate) fn read_bytes(application: &str, target: &str) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    let target = wide_target(application, target)?;
    Ok(Zeroizing::new(read_raw(&target)?.blob()?.to_vec()))
}

/// 같은 이름의 항목이 이미 있으면 덮어쓰지 않고 `AlreadyExists`를 돌려준다.
pub(crate) fn write_bytes(
    application: &str, target: &str, label: &str, bytes: &mut [u8],
    claim: impl FnOnce() -> Result<(), KeyAccessError>,
) -> Result<(), KeyAccessError> {
    write_credential(application, target, label, bytes, false, claim)
}

pub(crate) fn replace_bytes(application: &str, target: &str, label: &str, bytes: &mut [u8]) -> Result<(), KeyAccessError> {
    write_credential(application, target, label, bytes, true, || Ok(()))
}

fn write_credential(
    application: &str, target: &str, label: &str, bytes: &mut [u8], replace: bool,
    claim: impl FnOnce() -> Result<(), KeyAccessError>,
) -> Result<(), KeyAccessError> {
    let mut target = wide_target(application, target)?;
    if label.trim().is_empty() || label.len() > 128 || label.chars().any(char::is_control)
        || bytes.is_empty() || bytes.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize
    {
        return Err(KeyAccessError::Invalid);
    }
    let mut label: Vec<u16> = label.encode_utf16().chain([0]).collect();
    // shortcut: CredWriteW에는 create-only 플래그가 없어 외부 쓰기와의 경쟁은 막을 수 없다.
    if !replace {
        match read_raw(&target) {
            Ok(_) => return Err(KeyAccessError::AlreadyExists),
            Err(KeyAccessError::Missing) => {}
            Err(error) => return Err(error),
        }
    }
    let value = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        Comment: label.as_mut_ptr(),
        CredentialBlobSize: bytes.len() as u32,
        CredentialBlob: bytes.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    claim()?;
    if unsafe { CredWriteW(&value, 0) } == 0 {
        return Err(KeyAccessError::Unavailable);
    }
    let saved = read_raw(&target).map_err(|_| KeyAccessError::OutcomeUnknown)?;
    if unsafe { (*saved.0).Persist } == CRED_PERSIST_LOCAL_MACHINE
        && saved.blob().is_ok_and(|blob| blob == bytes)
    {
        Ok(())
    } else {
        Err(KeyAccessError::OutcomeUnknown)
    }
}

pub(crate) fn delete_bytes(application: &str, target: &str) -> Result<(), KeyAccessError> {
    let target = wide_target(application, target)?;
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
        Ok(())
    } else {
        Err(last_error())
    }
}

fn valid_payload(payload: &[u8]) -> bool {
    payload.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize
        && std::str::from_utf8(payload).ok().and_then(|text| text.split_once('\n'))
            .is_some_and(|(id, secret)| super::valid_payload_fields(id, secret)
                && [id, secret].into_iter().all(|field| field.encode_utf16().count() <= MAX_FIELD_UNITS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_payload_preserves_utf8_and_rejects_invalid_fields() {
        assert!(valid_payload("한글\nsecret".as_bytes()));
        assert!(!valid_payload(b"id\nsecret\n"));
        assert!(!valid_payload(b"\nsecret"));
        assert!(!valid_payload(b"id\n\xff"));
        assert!(!valid_payload(format!("id\n{}", "a".repeat(MAX_FIELD_UNITS + 1)).as_bytes()));
    }

    const TARGET: &str = "dev.zxt.desktop.s3:v1:test-only-0000";

    #[test]
    fn invalid_s3_payloads_and_foreign_targets_stop_before_the_vault() {
        for payload in [&b"id\nsecret\n"[..], b"\nsecret", b"id\n\xff", b"missing-separator"] {
            let result = write_new(TARGET, "label", &mut payload.to_vec(), || panic!("unexpected claim"));
            assert_eq!(result, Err(KeyAccessError::Invalid));
        }
        for target in ["dev.zxt.desktop.ssh:v1:abc", PREFIX, "", "dev.zxt.desktop.s3:v1:\n"] {
            let result = write_bytes(PREFIX, target, "label", &mut b"x".to_vec(), || panic!("unexpected claim"));
            assert_eq!(result, Err(KeyAccessError::Invalid));
            assert_eq!(read_bytes(PREFIX, target).err(), Some(KeyAccessError::Invalid));
            assert_eq!(delete_bytes(PREFIX, target), Err(KeyAccessError::Invalid));
        }
        assert_eq!(
            write_bytes(PREFIX, TARGET, "label", &mut Vec::new(), || panic!("unexpected claim")),
            Err(KeyAccessError::Invalid)
        );
        assert_eq!(
            write_bytes("", TARGET, "label", &mut b"x".to_vec(), || panic!("unexpected claim")),
            Err(KeyAccessError::Invalid)
        );
    }

    /// v0.1.1의 `write_new`가 만들던 항목을 같은 API로 직접 만든 뒤 새 층으로 읽는다.
    #[test]
    #[ignore = "실제 Windows 자격 증명 관리자에 시험 항목을 쓴다"]
    fn credential_written_before_the_raw_layer_is_read_and_not_duplicated() {
        let _ = delete_bytes(PREFIX, TARGET);
        let mut target: Vec<u16> = TARGET.encode_utf16().chain([0]).collect();
        let mut label: Vec<u16> = "ZXT S3 · test".encode_utf16().chain([0]).collect();
        let mut payload = b"S02_TEST_ONLY_ACCESS_KEY\nS02_TEST_ONLY_SECRET".to_vec();
        let value = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            Comment: label.as_mut_ptr(),
            CredentialBlobSize: payload.len() as u32,
            CredentialBlob: payload.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        assert_ne!(unsafe { CredWriteW(&value, 0) }, 0);

        let key = read(TARGET).unwrap();
        assert!(key.0.access_key_id() == "S02_TEST_ONLY_ACCESS_KEY");
        assert!(key.0.secret_access_key() == "S02_TEST_ONLY_SECRET");
        let mut again = payload.clone();
        assert_eq!(write_new(TARGET, "label", &mut again, || Ok(())), Err(KeyAccessError::AlreadyExists));
        assert_eq!(read_bytes(PREFIX, TARGET).unwrap().as_slice(), payload.as_slice());
        delete_bytes(PREFIX, TARGET).unwrap();
        assert_eq!(read_bytes(PREFIX, TARGET).err(), Some(KeyAccessError::Missing));
        assert_eq!(delete_bytes(PREFIX, TARGET), Err(KeyAccessError::Missing));
    }

    #[test]
    #[ignore = "실제 Windows 자격 증명 관리자에 시험 항목을 쓴다"]
    fn raw_bytes_round_trip_under_another_application() {
        const APPLICATION: &str = "dev.zxt.desktop.test:v1:";
        let target = format!("{APPLICATION}raw-round-trip");
        let _ = delete_bytes(APPLICATION, &target);
        write_bytes(APPLICATION, &target, "ZXT 시험", &mut "비밀\n값".as_bytes().to_vec(), || Ok(())).unwrap();
        assert_eq!(read_bytes(APPLICATION, &target).unwrap().as_slice(), "비밀\n값".as_bytes());
        assert_eq!(read_bytes(PREFIX, &target).err(), Some(KeyAccessError::Invalid));
        assert_eq!(
            write_bytes(APPLICATION, &target, "ZXT 시험", &mut b"x".to_vec(), || Ok(())),
            Err(KeyAccessError::AlreadyExists)
        );
        delete_bytes(APPLICATION, &target).unwrap();
    }
}
