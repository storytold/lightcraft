//! The shell's file operation and the Win32 calls around it. Every `unsafe` block is such a call;
//! the module's functions are safe.
#![allow(unsafe_code)]

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::{E_ABORT, HANDLE, HWND, LPARAM, MAX_PATH, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, MOVE_FILE_FLAGS,
    MoveFileExW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::GetThreadId;
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
    COPYENGINE_E_SHARING_VIOLATION_SRC, COPYENGINE_E_USER_CANCELLED, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, IsWindowVisible, PostMessageW, WM_CLOSE};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, Result, implement_decl};

use crate::Error;

/// `GetDriveTypeW` for a disk that stays in the computer (or one like it, on a cable).
const DRIVE_FIXED: u32 = 3;

/// A file's number on its volume, and the volume's.
pub type FileNumber = (u64, [u8; 16]);

/// The number of the file (or link itself) at `path`. `None`: there is none, or the disk doesn't say.
pub fn file_id(path: &Path) -> Option<FileNumber> {
    use std::os::windows::fs::OpenOptionsExt;
    /// The link itself, not what it leads to.
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // (no access is asked for, so a file another program has open answers too)
    let file = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the open `file` owns the handle for the call, and the writable buffer has exactly the type and size asked
    // for with `FileIdInfo`.
    let asked =
        unsafe { GetFileInformationByHandleEx(HANDLE(file.as_raw_handle()), FileIdInfo, (&raw mut info).cast(), size_of::<FILE_ID_INFO>() as u32) };
    asked.ok()?;
    let id = info.FileId.Identifier;
    (id != [0; 16]).then_some((info.VolumeSerialNumber, id))
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// COM on this thread, for as long as this value lives.
struct Com;

impl Com {
    fn start() -> Result<Self> {
        // SAFETY: a plain call. It is paired with the `CoUninitialize` in `drop` only when it worked.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful `CoInitializeEx` of `start`, on the same thread (`run`
        // makes and drops it), after every COM object `run` made is gone.
        unsafe { CoUninitialize() }
    }
}

/// What the shell said about the one file.
#[derive(Default)]
struct Said {
    /// The number of the file meant, from before the shell looked at its path.
    before: Option<FileNumber>,
    /// The file meant wasn't certainly at the path any more when the shell was about to move it, and it was stopped.
    replaced: bool,
    /// It was about to delete the file for good, and was stopped.
    not_the_bin: bool,
    /// How the move ended, and the file's new place.
    moved: Option<(HRESULT, Option<PathBuf>)>,
}

/// Follows the operation: lets it go on only when the file meant goes to the Recycle Bin.
struct Watch(Arc<Mutex<Said>>);

implement_decl! {
    impl Watch as Watch_Impl: [IFileOperationProgressSink]
}

impl IFileOperationProgressSink_Impl for Watch_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Result<()> {
        let to_the_bin = flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0;
        let before = self.0.lock().unwrap_or_else(PoisonError::into_inner).before;
        // (the last time the shell asks: a sync program can have put another file at the path since `before`)
        let replaced = !item.as_ref().and_then(path_of).is_some_and(|at| crate::is_the_file(&at, before));
        if to_the_bin && !replaced {
            return Ok(());
        }
        let mut said = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        said.not_the_bin = !to_the_bin;
        said.replaced = replaced;
        // (an error here cancels the operation before the file is touched)
        Err(E_ABORT.into())
    }

    fn PostDeleteItem(&self, _flags: u32, _item: Ref<IShellItem>, ended: HRESULT, now: Ref<IShellItem>) -> Result<()> {
        let at = now.as_ref().and_then(path_of);
        self.0.lock().unwrap_or_else(PoisonError::into_inner).moved = Some((ended, at));
        Ok(())
    }

    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// Where a shell item is on the disk.
fn path_of(item: &IShellItem) -> Option<PathBuf> {
    // SAFETY: the shell hands back a NUL-terminated string of its own, read once and then freed
    // with `CoTaskMemFree`, as `GetDisplayName` asks.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.as_ptr().cast()));
        Some(path)
    }
}

/// Moves the file at `path` (absolute, no `\\?\`) to the Recycle Bin, unless it is not the one with the number `before`
/// any more. Called on a thread of its own.
pub(crate) fn recycle(path: &Path, before: Option<FileNumber>) -> std::result::Result<Option<PathBuf>, Error> {
    let said = Arc::new(Mutex::new(Said { before, ..Default::default() }));
    let ran = run(path, &said);
    let said = std::mem::take(&mut *said.lock().unwrap_or_else(PoisonError::into_inner));
    if said.replaced {
        return Err(Error::Replaced("something else may have just been put in its place, so nothing was moved".into()));
    }
    if said.not_the_bin {
        return Err(Error::NoBin);
    }
    match (said.moved, ran) {
        (Some((ended, at)), _) if ended.is_ok() => Ok(at),
        (Some((ended, _)), _) => Err(why(ended)),
        (None, Err(e)) => Err(why(e.code())),
        (None, Ok(())) => Err(Error::Failed("Windows did not move the file to the Recycle Bin".into())),
    }
}

fn run(path: &Path, said: &Arc<Mutex<Said>>) -> Result<()> {
    let _com = Com::start()?;
    let name = wide(path);
    let watch: IFileOperationProgressSink = Watch(Arc::clone(said)).into();
    // SAFETY: `name` is NUL-terminated and outlives the calls; the interfaces are kept alive by
    // their own values until after `PerformOperations`, which returns when the operation is over.
    unsafe {
        let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        // no windows and no questions, but for one: a file the shell finds too large for the bin gets
        // past `PreDeleteItem`, and would be deleted for good without a word if it were not for
        // `FOF_WANTNUKEWARNING`, with which Windows asks first (`answer_no` answers)
        operation.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOFX_RECYCLEONDELETE
                | FOF_NOCONFIRMATION
                | FOF_NOERRORUI
                | FOF_SILENT
                | FOF_NO_CONNECTED_ELEMENTS
                | FOFX_EARLYFAILURE
                | FOF_WANTNUKEWARNING,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
        operation.DeleteItem(&item, &watch)?;
        operation.PerformOperations()
    }
}

/// Why the shell didn't move the file, from its answer.
fn why(code: HRESULT) -> Error {
    if code == COPYENGINE_E_RECYCLE_BIN_NOT_FOUND {
        return Error::NoBin;
    }
    // (the shell's own codes have no message in the system)
    Error::Failed(match code {
        COPYENGINE_E_SHARING_VIOLATION_SRC => "another app is using the file".into(),
        COPYENGINE_E_ACCESS_DENIED_SRC => "Windows doesn't allow moving the file".into(),
        // (what `answer_no` leads to)
        COPYENGINE_E_USER_CANCELLED => "Windows could only delete the file for good, so it was left where it is".into(),
        COPYENGINE_E_RECYCLE_SIZE_TOO_BIG => crate::TOO_LARGE.into(),
        COPYENGINE_E_RECYCLE_PATH_TOO_LONG => "its path is too long for the Recycle Bin".into(),
        code => match code.message().trim() {
            "" => format!("Windows could not move the file to the Recycle Bin (error {:#010x})", code.0),
            message => message.to_owned(),
        },
    })
}

/// The top of the disk that holds `path`, NUL-terminated.
fn top_of(path: &Path) -> Option<Vec<u16>> {
    let name = wide(path);
    let mut top = vec![0u16; name.len().max(MAX_PATH as usize)];
    // SAFETY: `name` is NUL-terminated, and `top` is given with its true length; both outlive the call.
    unsafe { GetVolumePathNameW(PCWSTR(name.as_ptr()), &mut top) }.is_ok().then_some(top)
}

/// Whether `folder` is on a fixed disk.
pub(crate) fn on_fixed_disk(folder: &Path) -> bool {
    // SAFETY: `top` is NUL-terminated and outlives the call.
    top_of(folder).is_some_and(|top| unsafe { GetDriveTypeW(PCWSTR(top.as_ptr())) } == DRIVE_FIXED)
}

/// Closes the windows the shell opened on `thread`, which is what their Cancel or No does. (The thread
/// makes no window of its own; the hidden ones are the system's.)
pub(crate) fn answer_no(thread: &impl AsRawHandle) {
    unsafe extern "system" fn close(window: HWND, _: LPARAM) -> BOOL {
        // SAFETY: plain calls with a window the system has just named; one that is gone by now makes
        // them fail, which is as good.
        unsafe {
            if IsWindowVisible(window).as_bool() {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        BOOL(1)
    }
    // SAFETY: `thread` keeps its handle open through both calls, and `close` neither unwinds nor uses
    // its parameter.
    unsafe {
        let id = GetThreadId(HANDLE(thread.as_raw_handle()));
        if id != 0 {
            let _ = EnumThreadWindows(id, Some(close), LPARAM(0));
        }
    }
}

/// What the person set for the Recycle Bin of one disk (its Properties window in Explorer).
pub(crate) struct Limits {
    /// "Don't move files to the Recycle Bin. Remove files immediately when deleted."
    pub(crate) off: bool,
    /// The largest file the bin takes, in bytes.
    pub(crate) largest: u64,
}

/// The settings of the Recycle Bin for the disk that holds `path`. `None`: Windows has none noted.
pub(crate) fn limits(path: &Path) -> Option<Limits> {
    let top = top_of(path)?;
    let mut volume = [0u16; 64];
    // SAFETY: `top` is NUL-terminated and ends in a backslash, as `GetVolumePathNameW` leaves it, and
    // `volume` is given with its true length; both outlive the call.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(top.as_ptr()), &mut volume) }.ok()?;
    // (`\\?\Volume{…}\`)
    let volume = String::from_utf16_lossy(&volume);
    let id = &volume[volume.find('{')?..=volume.find('}')?];
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}");
    let megabytes = setting(&key, "MaxCapacity")?;
    Some(Limits { off: setting(&key, "NukeOnDelete").is_some_and(|on| on != 0), largest: u64::from(megabytes) << 20 })
}

/// A number from the person's part of the registry.
fn setting(key: &str, name: &str) -> Option<u32> {
    let (key, name) = (wide(Path::new(key)), wide(Path::new(name)));
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: both names are NUL-terminated; `value` has the `size` bytes it is given with, and
    // `RRF_RT_REG_DWORD` lets nothing but a 32-bit number through. All outlive the call.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    read.is_ok().then_some(value)
}

/// Renames `from` to `to` on the same disk; fails when something is at `to`.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both strings are NUL-terminated and outlive the call. Without flags it neither
    // replaces a file nor copies one to another disk.
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }.map_err(|_| std::io::Error::last_os_error())
}
