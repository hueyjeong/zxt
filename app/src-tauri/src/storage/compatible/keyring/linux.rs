use std::{
    ffi::{CString, c_char, c_int, c_uint, c_void},
    ptr::{null, null_mut},
    slice,
    sync::LazyLock,
};

use libloading::Library;
use zeroize::Zeroizing;

use super::{APPLICATION, KeyAccessError, ServiceKey, decode};

type Ptr = *mut c_void;
type Release = unsafe extern "C" fn(Ptr);

#[repr(C)]
struct List {
    data: Ptr,
    next: *mut List,
    prev: *mut List,
}

struct Owned(Ptr, Release);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0) }
    }
}

struct SearchResults(*mut List, unsafe extern "C" fn(*mut List, Release), Release);

impl Drop for SearchResults {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0, self.2) }
    }
}

// GLib에 등록된 타입이 라이브러리의 코드 주소를 유지하므로 성공한 로드는 프로세스 수명 동안 유지한다.
static LIBSECRET: LazyLock<Option<Library>> =
    LazyLock::new(|| unsafe { Library::new("libsecret-1.so.0").ok() });

macro_rules! with_symbols {
    ($library:ident, $body:block) => {{
        let $library = LIBSECRET.as_ref().ok_or(KeyAccessError::Unavailable)?;
        macro_rules! symbol {
            ($name:ident: $ty:ty) => {
                *$library
                    .get::<$ty>(stringify!($name).as_bytes())
                    .map_err(|_| KeyAccessError::Unavailable)?
            };
        }
        $body
    }};
}

mod prompt;
mod write;
pub(crate) use write::{replace_bytes, write_bytes, write_new};

/// 다른 기능이 쓰는 비밀 입력 창이다. 창을 닫을 때까지 기다리고, 취소하면 `Cancelled`다.
pub(crate) async fn prompt_secret<R: tauri::Runtime>(
    window: tauri::Window<R>,
    spec: &'static crate::desktop_dialog::PromptSpec,
    description: String,
) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    let (_open, closed) = tokio::sync::watch::channel(false);
    prompt::prompt(window, spec, description, closed).await
}

const S3_PROMPT: crate::desktop_dialog::PromptSpec = crate::desktop_dialog::PromptSpec {
    title: "S3 호환 키 등록",
    labels: &["_Access Key ID", "_Secret Access Key"],
    max_len: 2560,
    charset: crate::desktop_dialog::Charset::Utf8,
};

/// S3 호환 키 등록 창이다. 값은 액세스 키 ID, LF, 비밀 키 순서다.
pub(crate) async fn prompt<R: tauri::Runtime>(
    window: tauri::Window<R>,
    description: String,
    closed: tokio::sync::watch::Receiver<bool>,
) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    prompt::prompt(window, &S3_PROMPT, description, closed).await
}

const SECRET_SEARCH_ALL: c_uint = 1 << 1;

struct Attributes {
    table: Owned,
    _target: CString,
    _application: CString,
}

impl Attributes {
    fn new(application: &str, target: &str) -> Result<Self, KeyAccessError> {
        if application.is_empty() || target.is_empty() {
            return Err(KeyAccessError::Invalid);
        }
        let target = CString::new(target).map_err(|_| KeyAccessError::Invalid)?;
        let application = CString::new(application).map_err(|_| KeyAccessError::Invalid)?;
        unsafe { with_symbols!(library, {
            let hash = symbol!(g_str_hash: unsafe extern "C" fn(*const c_void) -> c_uint);
            let equal = symbol!(g_str_equal: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int);
            let table_new = symbol!(g_hash_table_new: unsafe extern "C" fn(
                unsafe extern "C" fn(*const c_void) -> c_uint,
                unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
            ) -> Ptr);
            let table_unref = symbol!(g_hash_table_unref: Release);
            let insert = symbol!(g_hash_table_insert: unsafe extern "C" fn(Ptr, *const c_char, *const c_char) -> c_int);
            let table = Owned(table_new(hash, equal), table_unref);
            insert(table.0, c"application".as_ptr(), application.as_ptr());
            insert(table.0, c"target".as_ptr(), target.as_ptr());
            Ok(Self { table, _target: target, _application: application })
        }) }
    }
}

pub(super) fn read(target: &str) -> Result<ServiceKey, KeyAccessError> {
    decode(&read_bytes(APPLICATION, target)?)
}

/// `application`과 `target` 속성이 모두 같은 항목 하나만 읽는다. 둘 이상이면 거부한다.
pub(crate) fn read_bytes(application: &str, target: &str) -> Result<Zeroizing<Vec<u8>>, KeyAccessError> {
    let attributes = Attributes::new(application, target)?;
    unsafe { with_symbols!(library, {
        let search = symbol!(secret_service_search_sync: unsafe extern "C" fn(
            Ptr, *const c_void, Ptr, c_uint, Ptr, *mut Ptr,
        ) -> *mut List);
        let free_list = symbol!(g_list_free_full: unsafe extern "C" fn(*mut List, Release));
        let unref = symbol!(g_object_unref: Release);
        let error_free = symbol!(g_error_free: Release);
        let service_get =
            symbol!(secret_service_get_sync: unsafe extern "C" fn(c_uint, Ptr, *mut Ptr) -> Ptr);
        let is_locked = symbol!(secret_item_get_locked: unsafe extern "C" fn(Ptr) -> c_int);
        let load = symbol!(secret_item_load_secret_sync: unsafe extern "C" fn(Ptr, Ptr, *mut Ptr) -> c_int);
        let get = symbol!(secret_item_get_secret: unsafe extern "C" fn(Ptr) -> Ptr);
        let bytes = symbol!(secret_value_get: unsafe extern "C" fn(Ptr, *mut usize) -> *const u8);
        let value_unref = symbol!(secret_value_unref: Release);

        // SECRET_SEARCH_ALL만 사용해서 중복 항목을 검출한다. 검색 중 잠금 해제나 비밀 로드는 없다.
        let mut error = null_mut();
        let service = service_get(0, null_mut(), &mut error);
        if !error.is_null() {
            error_free(error);
            return Err(KeyAccessError::Unavailable);
        }
        if service.is_null() {
            return Err(KeyAccessError::Unavailable);
        }
        let service = Owned(service, unref);
        let mut error = null_mut();
        let items = search(
            service.0,
            null(),
            attributes.table.0,
            SECRET_SEARCH_ALL,
            null_mut(),
            &mut error,
        );
        let items = SearchResults(items, free_list, unref);
        if !error.is_null() {
            error_free(error);
            return Err(KeyAccessError::Unavailable);
        }
        let item = items.0.as_ref().ok_or(KeyAccessError::Missing)?;
        if !item.next.is_null() {
            return Err(KeyAccessError::Invalid);
        }
        if is_locked(item.data) != 0 {
            return Err(KeyAccessError::Locked);
        }
        if load(item.data, null_mut(), null_mut()) == 0 {
            return Err(if is_locked(item.data) != 0 {
                KeyAccessError::Locked
            } else {
                KeyAccessError::Unavailable
            });
        }
        let value = get(item.data);
        if value.is_null() {
            return Err(KeyAccessError::Unavailable);
        }
        let value = Owned(value, value_unref);
        let mut len = 0;
        let payload = bytes(value.0, &mut len);
        if payload.is_null() {
            return Err(KeyAccessError::Invalid);
        }
        Ok(Zeroizing::new(slice::from_raw_parts(payload, len).to_vec()))
    }) }
}

/// 같은 속성의 항목을 모두 지운다. 지울 항목이 없으면 `Missing`이다.
pub(crate) fn delete_bytes(application: &str, target: &str) -> Result<(), KeyAccessError> {
    let attributes = Attributes::new(application, target)?;
    unsafe { with_symbols!(library, {
        let search = symbol!(secret_service_search_sync: unsafe extern "C" fn(
            Ptr, *const c_void, Ptr, c_uint, Ptr, *mut Ptr,
        ) -> *mut List);
        let free_list = symbol!(g_list_free_full: unsafe extern "C" fn(*mut List, Release));
        let unref = symbol!(g_object_unref: Release);
        let error_free = symbol!(g_error_free: Release);
        let service_get =
            symbol!(secret_service_get_sync: unsafe extern "C" fn(c_uint, Ptr, *mut Ptr) -> Ptr);
        let delete = symbol!(secret_item_delete_sync: unsafe extern "C" fn(Ptr, Ptr, *mut Ptr) -> c_int);

        let mut error = null_mut();
        let service = service_get(0, null_mut(), &mut error);
        if !error.is_null() {
            error_free(error);
            return Err(KeyAccessError::Unavailable);
        }
        if service.is_null() {
            return Err(KeyAccessError::Unavailable);
        }
        let service = Owned(service, unref);
        let mut error = null_mut();
        let items = search(
            service.0,
            null(),
            attributes.table.0,
            SECRET_SEARCH_ALL,
            null_mut(),
            &mut error,
        );
        let items = SearchResults(items, free_list, unref);
        if !error.is_null() {
            error_free(error);
            return Err(KeyAccessError::Unavailable);
        }
        let mut item = items.0;
        if item.is_null() {
            return Err(KeyAccessError::Missing);
        }
        while let Some(current) = item.as_ref() {
            let mut error = null_mut();
            if delete(current.data, null_mut(), &mut error) == 0 {
                if !error.is_null() {
                    error_free(error);
                }
                return Err(KeyAccessError::Unavailable);
            }
            item = current.next;
        }
        Ok(())
    }) }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, process::{Command, Stdio}};

    use super::*;

    const TARGET: &str = "dev.zxt.desktop.s3:v1:test-only-0000";

    /// v0.1.1의 `write_new`와 같은 속성으로 secret-tool이 만든 항목을 새 층으로 읽는다.
    #[test]
    #[ignore = "실제 Secret Service와 secret-tool에 시험 항목을 쓴다"]
    fn item_written_before_the_raw_layer_is_read_and_not_duplicated() {
        let _ = delete_bytes(APPLICATION, TARGET);
        let mut store = Command::new("secret-tool")
            .args(["store", "--label=ZXT S3 · test", "application", APPLICATION, "target", TARGET])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        store.stdin.take().unwrap().write_all(b"S02_TEST_ONLY_ACCESS_KEY\nS02_TEST_ONLY_SECRET").unwrap();
        assert!(store.wait().unwrap().success());

        let key = read(TARGET).unwrap();
        assert!(key.0.access_key_id() == "S02_TEST_ONLY_ACCESS_KEY");
        assert!(key.0.secret_access_key() == "S02_TEST_ONLY_SECRET");
        assert_eq!(
            write_new(TARGET, "label", &mut b"a\nb".to_vec(), || Ok(())),
            Err(KeyAccessError::AlreadyExists)
        );
        assert_eq!(read_bytes("dev.zxt.desktop.ssh", TARGET).err(), Some(KeyAccessError::Missing));
        delete_bytes(APPLICATION, TARGET).unwrap();
        assert_eq!(read_bytes(APPLICATION, TARGET).err(), Some(KeyAccessError::Missing));
        assert_eq!(delete_bytes(APPLICATION, TARGET), Err(KeyAccessError::Missing));
    }
}
