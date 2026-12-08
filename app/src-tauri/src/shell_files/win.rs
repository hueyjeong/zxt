//! Windows 셸과 주고받는 부분이다. COM 객체는 모두 메인(STA) 스레드에서 만들고 쓴다.

use std::{
    cell::Cell,
    ffi::OsString,
    mem::ManuallyDrop,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use tauri::{AppHandle, Runtime};
use windows::Win32::{
    Foundation::{
        DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_DVASPECT,
        DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, E_FAIL, E_INVALIDARG, E_NOTIMPL, GlobalFree, HGLOBAL, MAX_PATH,
        HWND, OLE_E_ADVISENOTSUPPORTED, POINT, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER,
        STG_E_READFAULT,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    System::{
        Com::{
            CoTaskMemFree, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG,
            STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
            TYMED, TYMED_HGLOBAL, TYMED_ISTREAM,
        },
        DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource, IDropSource_Impl,
            OleSetClipboard, ReleaseStgMedium,
        },
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    Graphics::Gdi::ScreenToClient,
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint},
    UI::Shell::{
        CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_PREFERREDDROPEFFECT, DragQueryFileW, FD_ATTRIBUTES,
        FD_FILESIZE, FD_PROGRESSUI, FILEDESCRIPTORW, HDROP, SHCreateStdEnumFmtEtc,
    },
};
use windows_core::{BOOL, HRESULT, Interface, PWSTR, Ref, Result as ComResult, implement};

use super::{DragOutcome, Error, VirtualEntry, VirtualSource};

/// 웹뷰가 보낸 `{"zxtDrop":"<토큰>"}` 메시지에 딸린 파일의 실제 경로를 토큰별로 보관한다.
pub(super) fn register_drop_handler(platform: tauri::webview::PlatformWebview) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs2};
    use webview2_com::{WebMessageReceivedEventHandler, take_pwstr};

    let handler = WebMessageReceivedEventHandler::create(Box::new(|_, args| {
        let Some(args) = args else { return Ok(()) };
        // SAFETY: 웹뷰가 넘긴 유효한 인자 객체이고, 돌려받은 문자열은 take_pwstr·take_path가 해제한다.
        unsafe {
            let mut source = PWSTR::null();
            args.Source(&mut source)?;
            if !tauri::Url::parse(&take_pwstr(source)).is_ok_and(|url| crate::navigation::app_origin(&url)) {
                return Ok(());
            }
            let mut message = PWSTR::null();
            // 문자열이 아닌 메시지는 오류를 돌려주므로 무시한다.
            if args.TryGetWebMessageAsString(&mut message).is_err() {
                return Ok(());
            }
            let Some(token) = super::dropped::token(&take_pwstr(message)) else { return Ok(()) };
            let objects = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>()?.AdditionalObjects()?;
            let mut count = 0;
            objects.Count(&mut count)?;
            let mut paths = Vec::new();
            for index in 0..count.min(super::dropped::MAX_PATHS as u32) {
                let Ok(file) = objects.GetValueAtIndex(index).and_then(|object| object.cast::<ICoreWebView2File>()) else {
                    continue;
                };
                let mut path = PWSTR::null();
                if file.Path(&mut path).is_ok() && !path.is_null() {
                    paths.push(take_path(path));
                }
            }
            super::dropped::store(token, paths);
        }
        Ok(())
    }));
    let mut token = 0;
    // SAFETY: 웹뷰 스레드에서 받은 컨트롤러이고, 처리기는 웹뷰가 참조를 잡아 수명을 유지한다.
    let registered =
        unsafe { platform.controller().CoreWebView2().and_then(|core| core.add_WebMessageReceived(&handler, &mut token)) };
    if let Err(error) = registered {
        eprintln!("놓은 파일 처리기 등록 실패: {error}");
    }
}

/// 비 UTF-16 경로도 그대로 보존하도록 직접 읽고 해제한다.
unsafe fn take_path(value: PWSTR) -> PathBuf {
    // SAFETY: 호출자가 CoTaskMemAlloc으로 할당된 null 종료 문자열을 넘긴다.
    unsafe {
        let path = PathBuf::from(OsString::from_wide(value.as_wide()));
        CoTaskMemFree(Some(value.0 as *const _));
        path
    }
}

pub(super) fn clipboard_paths() -> Result<Option<Vec<PathBuf>>, Error> {
    // SAFETY: 클립보드를 연 동안만 핸들을 쓰고, 연 뒤에는 항상 닫는다.
    unsafe {
        if IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_err() {
            return Ok(None);
        }
        // 다른 프로그램이 클립보드를 잠깐 잡고 있을 수 있다.
        let mut opened = OpenClipboard(None);
        for _ in 0..5 {
            if opened.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            opened = OpenClipboard(None);
        }
        opened.map_err(|error| Error::Clipboard(error.message()))?;
        let paths = GetClipboardData(u32::from(CF_HDROP.0)).map(|handle| {
            let drop = HDROP(handle.0);
            (0..DragQueryFileW(drop, u32::MAX, None))
                .map(|index| {
                    let mut buffer = vec![0u16; DragQueryFileW(drop, index, None) as usize + 1];
                    let length = DragQueryFileW(drop, index, Some(&mut buffer)) as usize;
                    PathBuf::from(OsString::from_wide(&buffer[..length]))
                })
                .collect::<Vec<_>>()
        });
        let _ = CloseClipboard();
        paths.map(Some).map_err(|error| Error::Clipboard(error.message()))
    }
}

/// 메인 스레드에서 `job`을 실행하고 결과를 기다린다.
async fn on_main_thread<R: Runtime, T: Send + 'static>(
    app: &AppHandle<R>,
    error: fn(String) -> Error,
    job: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = sender.send(job());
    })
    .map_err(|e| error(e.to_string()))?;
    receiver.await.map_err(|_| error("메인 스레드 작업이 끝나지 않았습니다".into()))?
}

pub(super) async fn set_clipboard<R: Runtime>(app: &AppHandle<R>, source: Arc<dyn VirtualSource>) -> Result<(), Error> {
    on_main_thread(app, Error::Clipboard, move || {
        let data = data_object(source);
        // 지연 렌더링을 유지하려고 OleFlushClipboard는 부르지 않는다.
        let mut result = unsafe { OleSetClipboard(&data) };
        for _ in 0..4 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
            result = unsafe { OleSetClipboard(&data) };
        }
        result.map_err(|error| Error::Clipboard(error.message()))
    })
    .await
}

pub(super) async fn start_drag<R: Runtime>(app: &AppHandle<R>, source: Arc<dyn VirtualSource>, window: isize) -> Result<DragOutcome, Error> {
    on_main_thread(app, Error::Drag, move || {
        let data = data_object(source);
        let inside = Arc::new(Mutex::new(None));
        let drop_source: IDropSource = DropSource { window: HWND(window as _), inside: inside.clone() }.into();
        let mut effect = DROPEFFECT_NONE;
        // SAFETY: 메인 스레드는 tao가 OleInitialize한 STA이고 두 객체는 호출이 끝날 때까지 살아 있다.
        let result = unsafe { DoDragDrop(&data, &drop_source, DROPEFFECT_COPY, &mut effect) };
        if let Some((x, y)) = *inside.lock().unwrap_or_else(PoisonError::into_inner) {
            return Ok(DragOutcome::Inside { x, y });
        }
        match result {
            DRAGDROP_S_DROP if effect.0 & DROPEFFECT_COPY.0 != 0 => Ok(DragOutcome::Copied),
            DRAGDROP_S_DROP | DRAGDROP_S_CANCEL => Ok(DragOutcome::Cancelled),
            hr => Err(Error::Drag(windows_core::Error::from(hr).message())),
        }
    })
    .await
}

#[implement(IDropSource)]
struct DropSource {
    window: HWND,
    inside: Arc<Mutex<Option<(i32, i32)>>>,
}

impl DropSource {
    /// 커서가 끌기를 시작한 창 위에 있으면 창 클라이언트 좌표를 돌려준다.
    fn over_window(&self) -> Option<(i32, i32)> {
        let mut point = POINT::default();
        // SAFETY: 지역 POINT에 쓰고, 창 핸들은 비교와 좌표 변환에만 쓴다.
        unsafe {
            GetCursorPos(&mut point).ok()?;
            if GetAncestor(WindowFromPoint(point), GA_ROOT) != self.window || !ScreenToClient(self.window, &mut point).as_bool() {
                return None;
            }
        }
        Some((point.x, point.y))
    }
}

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            // 같은 창 안에서 놓으면 웹뷰에 내용을 넘기지 않고 취소한 뒤 위치만 알린다.
            match self.over_window() {
                Some(point) => {
                    *self.inside.lock().unwrap_or_else(PoisonError::into_inner) = Some(point);
                    DRAGDROP_S_CANCEL
                }
                None => DRAGDROP_S_DROP,
            }
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn data_object(source: Arc<dyn VirtualSource>) -> IDataObject {
    // SAFETY: 상수 문자열로 형식을 등록한다. 등록 번호는 항상 u16 범위다.
    let format = |name| unsafe { RegisterClipboardFormatW(name) } as u16;
    VirtualData {
        source,
        entries: OnceLock::new(),
        stored: Mutex::new(Vec::new()),
        descriptor: format(CFSTR_FILEDESCRIPTORW),
        contents: format(CFSTR_FILECONTENTS),
        preferred: format(CFSTR_PREFERREDDROPEFFECT),
    }
    .into()
}

#[implement(IDataObject)]
struct VirtualData {
    source: Arc<dyn VirtualSource>,
    /// `VirtualSource::entries`를 한 번만 부르고 결과를 보관한다. 실패는 `None`이다.
    entries: OnceLock<Option<Vec<VirtualEntry>>>,
    /// 탐색기가 SetData로 넘긴 셸 형식("Performed DropEffect" 등)의 HGLOBAL 내용이다.
    stored: Mutex<Vec<(u16, Vec<u8>)>>,
    descriptor: u16,
    contents: u16,
    preferred: u16,
}

impl VirtualData {
    fn entries(&self) -> ComResult<&[VirtualEntry]> {
        self.entries
            .get_or_init(|| self.source.entries().map_err(|error| eprintln!("가상 파일 목록 실패: {error}")).ok())
            .as_deref()
            .ok_or_else(|| E_FAIL.into())
    }

    fn stored(&self, format: u16) -> Option<Vec<u8>> {
        let stored = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        stored.iter().find(|(cf, _)| *cf == format).map(|(_, bytes)| bytes.clone())
    }

    fn query(&self, format: &FORMATETC) -> HRESULT {
        if format.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }
        let tymed = if format.cfFormat == self.contents {
            TYMED_ISTREAM
        } else if format.cfFormat == self.descriptor || format.cfFormat == self.preferred || self.stored(format.cfFormat).is_some() {
            TYMED_HGLOBAL
        } else {
            return DV_E_FORMATETC;
        };
        if format.tymed & tymed.0 as u32 == 0 { DV_E_TYMED } else { S_OK }
    }

    fn descriptor_bytes(&self) -> ComResult<Vec<u8>> {
        let entries = self.entries()?;
        let mut bytes = (entries.len() as u32).to_ne_bytes().to_vec();
        for entry in entries {
            let name: Vec<u16> = entry.path.encode_utf16().collect();
            if name.len() >= MAX_PATH as usize {
                return Err(windows_core::Error::new(E_FAIL, format!("경로가 너무 깁니다: {}", entry.path)));
            }
            let mut file_name = [0u16; MAX_PATH as usize];
            file_name[..name.len()].copy_from_slice(&name);
            let mut descriptor = FILEDESCRIPTORW {
                dwFlags: (FD_ATTRIBUTES.0 | FD_PROGRESSUI.0) as u32,
                dwFileAttributes: if entry.is_dir { FILE_ATTRIBUTE_DIRECTORY.0 } else { FILE_ATTRIBUTE_NORMAL.0 },
                cFileName: file_name,
                ..Default::default()
            };
            if let Some(size) = entry.size.filter(|_| !entry.is_dir) {
                descriptor.dwFlags |= FD_FILESIZE.0 as u32;
                descriptor.nFileSizeHigh = (size >> 32) as u32;
                descriptor.nFileSizeLow = size as u32;
            }
            // SAFETY: FILEDESCRIPTORW는 packed(1) 평범한 데이터라 바이트로 그대로 읽어도 된다.
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&raw const descriptor).cast::<u8>(), size_of::<FILEDESCRIPTORW>())
            });
        }
        Ok(bytes)
    }
}

impl IDataObject_Impl for VirtualData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> ComResult<STGMEDIUM> {
        // SAFETY: 호출자가 유효한 FORMATETC 포인터를 넘긴다.
        let format = unsafe { format.as_ref() }.ok_or(E_INVALIDARG)?;
        self.query(format).ok()?;
        if format.cfFormat == self.contents {
            let index = usize::try_from(format.lindex).map_err(|_| DV_E_LINDEX)?;
            let entry = self.entries()?.get(index).filter(|entry| !entry.is_dir).ok_or(DV_E_LINDEX)?;
            let stream: IStream =
                VirtualStream { source: self.source.clone(), index, size: entry.size, position: Cell::new(0) }.into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(stream)) },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }
        let bytes = match self.stored(format.cfFormat) {
            Some(bytes) => bytes,
            None if format.cfFormat == self.descriptor => self.descriptor_bytes()?,
            None => DROPEFFECT_COPY.0.to_ne_bytes().to_vec(),
        };
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal(&bytes)? },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _format: *const FORMATETC, _medium: *mut STGMEDIUM) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        // SAFETY: 호출자가 유효한 FORMATETC 포인터를 넘긴다.
        unsafe { format.as_ref() }.map_or(E_INVALIDARG, |format| self.query(format))
    }

    fn GetCanonicalFormatEtc(&self, input: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        // SAFETY: 호출자가 유효한 FORMATETC 포인터를 넘긴다.
        let (Some(input), Some(output)) = (unsafe { input.as_ref() }, unsafe { output.as_mut() }) else {
            return E_INVALIDARG;
        };
        *output = FORMATETC { ptd: std::ptr::null_mut(), ..*input };
        DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, format: *const FORMATETC, medium: *const STGMEDIUM, release: BOOL) -> ComResult<()> {
        // SAFETY: 호출자가 유효한 FORMATETC·STGMEDIUM 포인터를 넘긴다.
        let (Some(format), Some(medium)) = (unsafe { format.as_ref() }, unsafe { medium.as_ref() }) else {
            return Err(E_INVALIDARG.into());
        };
        if medium.tymed != TYMED_HGLOBAL.0 as u32 || format.cfFormat == self.descriptor || format.cfFormat == self.contents {
            return Err(DV_E_FORMATETC.into());
        }
        // SAFETY: tymed가 HGLOBAL이므로 hGlobal 필드가 유효하다.
        let bytes = unsafe { hglobal_bytes(medium.u.hGlobal) }?;
        {
            let mut stored = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
            stored.retain(|(cf, _)| *cf != format.cfFormat);
            stored.push((format.cfFormat, bytes));
        }
        if release.as_bool() {
            // SAFETY: 성공했고 release가 참이면 매체 소유권이 이 객체로 넘어온다.
            unsafe { ReleaseStgMedium(medium as *const STGMEDIUM as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> ComResult<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let format = |cf: u16, tymed: TYMED| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: tymed.0 as u32,
        };
        let mut formats =
            vec![format(self.descriptor, TYMED_HGLOBAL), format(self.contents, TYMED_ISTREAM), format(self.preferred, TYMED_HGLOBAL)];
        let stored = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        formats.extend(stored.iter().filter(|(cf, _)| *cf != self.preferred).map(|(cf, _)| format(*cf, TYMED_HGLOBAL)));
        // SAFETY: 형식 배열은 호출 동안 살아 있고 열거자가 복사한다.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(&self, _format: *const FORMATETC, _advf: u32, _sink: Ref<IAdviseSink>) -> ComResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _connection: u32) -> ComResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> ComResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

fn hglobal(bytes: &[u8]) -> ComResult<HGLOBAL> {
    // SAFETY: 새로 할당한 핸들을 잠근 동안만 크기 안에서 쓴다.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            let error = windows_core::Error::from_thread();
            let _ = GlobalFree(Some(handle));
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
        // 마지막 잠금을 풀면 FALSE를 돌려주므로 결과는 무시한다.
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

unsafe fn hglobal_bytes(handle: HGLOBAL) -> ComResult<Vec<u8>> {
    // SAFETY: 호출자가 유효한 HGLOBAL을 넘기고, 잠근 동안만 크기 안에서 읽는다.
    unsafe {
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            return Err(windows_core::Error::from_thread());
        }
        let bytes = std::slice::from_raw_parts(pointer.cast::<u8>(), GlobalSize(handle)).to_vec();
        let _ = GlobalUnlock(handle);
        Ok(bytes)
    }
}

#[implement(IStream)]
struct VirtualStream {
    source: Arc<dyn VirtualSource>,
    index: usize,
    size: Option<u64>,
    position: Cell<u64>,
}

impl ISequentialStream_Impl for VirtualStream_Impl {
    fn Read(&self, buffer: *mut core::ffi::c_void, requested: u32, read: *mut u32) -> HRESULT {
        if buffer.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        // 요청보다 적게 채우면 끝으로 보는 호출자가 있으므로 끝이나 오류가 아니면 요청 크기를 다 채운다.
        // SAFETY: 호출자가 `requested` 바이트 이상인 버퍼를 넘긴다.
        let buffer = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), requested as usize) };
        let mut filled = 0;
        let mut result = S_OK;
        while filled < buffer.len() {
            match self.source.read(self.index, self.position.get(), &mut buffer[filled..]) {
                Ok(0) => break,
                Ok(count) => {
                    filled += count;
                    self.position.set(self.position.get() + count as u64);
                }
                Err(error) => {
                    eprintln!("가상 파일 읽기 실패: {error}");
                    result = STG_E_READFAULT;
                    break;
                }
            }
        }
        if !read.is_null() {
            // SAFETY: null이 아닌 출력 포인터다.
            unsafe { *read = filled as u32 };
        }
        result
    }

    fn Write(&self, _buffer: *const core::ffi::c_void, _length: u32, _written: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for VirtualStream_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, new_position: *mut u64) -> ComResult<()> {
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.position.get(),
            STREAM_SEEK_END => self.size.ok_or(STG_E_INVALIDFUNCTION)?,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let target = base.checked_add_signed(offset).ok_or(STG_E_INVALIDFUNCTION)?;
        self.position.set(target);
        if !new_position.is_null() {
            // SAFETY: null이 아닌 출력 포인터다.
            unsafe { *new_position = target };
        }
        Ok(())
    }

    fn SetSize(&self, _size: u64) -> ComResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _target: Ref<IStream>, _length: u64, _read: *mut u64, _written: *mut u64) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _flags: &STGC) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn Revert(&self) -> ComResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(&self, _offset: u64, _length: u64, _kind: &LOCKTYPE) -> ComResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _offset: u64, _length: u64, _kind: u32) -> ComResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, _flags: &STATFLAG) -> ComResult<()> {
        let size = self.size.ok_or(E_NOTIMPL)?;
        // SAFETY: 호출자가 쓸 수 있는 STATSTG 포인터를 넘긴다. 이름은 넣지 않는다(pwcsName = null).
        let stat = unsafe { stat.as_mut() }.ok_or(STG_E_INVALIDPOINTER)?;
        *stat = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: size, ..Default::default() };
        Ok(())
    }

    fn Clone(&self) -> ComResult<IStream> {
        Ok(VirtualStream {
            source: self.source.clone(),
            index: self.index,
            size: self.size,
            position: Cell::new(self.position.get()),
        }
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        listed: AtomicUsize,
        large: Vec<u8>,
    }

    impl VirtualSource for Fake {
        fn entries(&self) -> std::io::Result<Vec<VirtualEntry>> {
            self.listed.fetch_add(1, Ordering::SeqCst);
            Ok(vec![
                VirtualEntry { path: "폴더".into(), is_dir: true, size: None },
                VirtualEntry { path: "폴더\\a.txt".into(), is_dir: false, size: Some(5) },
                VirtualEntry { path: "big.bin".into(), is_dir: false, size: None },
            ])
        }

        fn read(&self, index: usize, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let data: &[u8] = match index {
                1 => b"hello",
                2 => &self.large,
                _ => return Err(std::io::Error::other("폴더")),
            };
            let rest = data.get(offset as usize..).unwrap_or_default();
            // 실제 원격 공급자처럼 짧게 끊어 돌려준다.
            let count = rest.len().min(buf.len()).min(10_000);
            buf[..count].copy_from_slice(&rest[..count]);
            Ok(count)
        }
    }

    fn formatetc(cf: u16, lindex: i32, tymed: TYMED) -> FORMATETC {
        FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex, tymed: tymed.0 as u32 }
    }

    fn format_id(name: windows_core::PCWSTR) -> u16 {
        unsafe { RegisterClipboardFormatW(name) as u16 }
    }

    fn take_bytes(mut medium: STGMEDIUM) -> Vec<u8> {
        assert_eq!(medium.tymed, TYMED_HGLOBAL.0 as u32);
        unsafe {
            let bytes = hglobal_bytes(medium.u.hGlobal).unwrap();
            ReleaseStgMedium(&mut medium);
            bytes
        }
    }

    fn take_stream(mut medium: STGMEDIUM) -> IStream {
        assert_eq!(medium.tymed, TYMED_ISTREAM.0 as u32);
        unsafe {
            let stream = (*medium.u.pstm).clone().unwrap();
            ReleaseStgMedium(&mut medium);
            stream
        }
    }

    fn read(stream: &IStream, length: usize) -> Vec<u8> {
        let mut buffer = vec![0u8; length];
        let mut count = 0;
        let hr = unsafe { stream.Read(buffer.as_mut_ptr().cast(), length as u32, Some(&mut count)) };
        assert_eq!(hr, S_OK);
        buffer.truncate(count as usize);
        buffer
    }

    #[test]
    fn data_object_serves_descriptors_and_streams() {
        let source = Arc::new(Fake { listed: AtomicUsize::new(0), large: (0..200_000u32).map(|i| i as u8).collect() });
        let data = data_object(source.clone());
        let descriptor = format_id(CFSTR_FILEDESCRIPTORW);
        let contents = format_id(CFSTR_FILECONTENTS);

        unsafe {
            assert_eq!(data.QueryGetData(&formatetc(descriptor, -1, TYMED_HGLOBAL)), S_OK);
            assert_eq!(data.QueryGetData(&formatetc(contents, 0, TYMED_HGLOBAL)), DV_E_TYMED);
            let preferred = take_bytes(data.GetData(&formatetc(format_id(CFSTR_PREFERREDDROPEFFECT), -1, TYMED_HGLOBAL)).unwrap());
            assert_eq!(preferred, DROPEFFECT_COPY.0.to_ne_bytes());

            let bytes = take_bytes(data.GetData(&formatetc(descriptor, -1, TYMED_HGLOBAL)).unwrap());
            assert_eq!(u32::from_ne_bytes(bytes[..4].try_into().unwrap()), 3);
            let descriptors: Vec<FILEDESCRIPTORW> = (0..3)
                .map(|i| std::ptr::read_unaligned(bytes[4 + i * size_of::<FILEDESCRIPTORW>()..].as_ptr().cast()))
                .collect();
            let name = |d: &FILEDESCRIPTORW| {
                let raw = d.cFileName;
                String::from_utf16_lossy(&raw[..raw.iter().position(|&c| c == 0).unwrap()])
            };
            assert_eq!(descriptors.iter().map(name).collect::<Vec<_>>(), ["폴더", "폴더\\a.txt", "big.bin"]);
            let attributes: Vec<u32> = descriptors.iter().map(|d| d.dwFileAttributes).collect();
            assert_eq!(attributes, [FILE_ATTRIBUTE_DIRECTORY.0, FILE_ATTRIBUTE_NORMAL.0, FILE_ATTRIBUTE_NORMAL.0]);
            let flags: Vec<u32> = descriptors.iter().map(|d| d.dwFlags).collect();
            assert!(flags.iter().all(|f| f & FD_PROGRESSUI.0 as u32 != 0));
            assert_eq!(flags.iter().map(|f| f & FD_FILESIZE.0 as u32 != 0).collect::<Vec<_>>(), [false, true, false]);
            let size = descriptors[1].nFileSizeLow;
            assert_eq!(size, 5);

            assert_eq!(data.GetData(&formatetc(contents, 0, TYMED_ISTREAM)).err().map(|e| e.code()), Some(DV_E_LINDEX));
            assert_eq!(data.GetData(&formatetc(contents, 9, TYMED_ISTREAM)).err().map(|e| e.code()), Some(DV_E_LINDEX));

            let small = take_stream(data.GetData(&formatetc(contents, 1, TYMED_ISTREAM)).unwrap());
            assert_eq!(read(&small, 100), b"hello");
            assert_eq!(read(&small, 100), b"");
            let mut position = 0;
            small.Seek(1, STREAM_SEEK_SET, Some(&mut position)).unwrap();
            assert_eq!(position, 1);
            assert_eq!(read(&small, 100), b"ello");
            let mut stat = STATSTG::default();
            small.Stat(&mut stat, STATFLAG(1)).unwrap();
            assert_eq!(stat.cbSize, 5);

            let big = take_stream(data.GetData(&formatetc(contents, 2, TYMED_ISTREAM)).unwrap());
            let first = read(&big, 1 << 20);
            assert_eq!(first, source.large[..(1 << 20).min(source.large.len())]);
            assert!(big.Seek(0, STREAM_SEEK_END, None).is_err());
            assert!(big.Stat(&mut stat, STATFLAG(1)).is_err());
        }
        assert_eq!(source.listed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn data_object_keeps_shell_formats_from_set_data() {
        let data = data_object(Arc::new(Fake { listed: AtomicUsize::new(0), large: Vec::new() }));
        let performed = format_id(windows_core::w!("Performed DropEffect"));
        let format = formatetc(performed, -1, TYMED_HGLOBAL);
        unsafe {
            assert_eq!(data.QueryGetData(&format), DV_E_FORMATETC);
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: hglobal(&DROPEFFECT_COPY.0.to_ne_bytes()).unwrap() },
                pUnkForRelease: ManuallyDrop::new(None),
            };
            data.SetData(&format, &medium, true).unwrap();
            assert_eq!(data.QueryGetData(&format), S_OK);
            assert_eq!(take_bytes(data.GetData(&format).unwrap()), DROPEFFECT_COPY.0.to_ne_bytes());
            assert!(data.EnumFormatEtc(DATADIR_GET.0 as u32).is_ok());
        }
    }
}
