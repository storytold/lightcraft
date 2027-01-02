//! Windows' Open dialog, for what a general dialog library leaves out: the dialog lists cameras and phones too, but
//! what is on them has no path, and the library answers that as it answers Cancel (issue #4155).
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, IShellItemArray, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::core::PCWSTR;

/// A dialog that chooses files or a folder.
#[derive(Clone, Debug, Default)]
pub struct OpenDialog {
    /// The window it belongs to, its `HWND` as an integer.
    pub parent: Option<isize>,
    /// Its title; Windows' own when `None`.
    pub title: Option<String>,
    /// The name of the one filter and the extensions it admits, without dots.
    pub filter: Option<(String, Vec<String>)>,
    /// The folder it opens in; the one Windows remembers when `None` or when it isn't there.
    pub folder: Option<PathBuf>,
    pub kind: OpenKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenKind {
    #[default]
    File,
    Files,
    Folder,
}

/// What came of an [`OpenDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    Cancelled,
    Paths(Vec<PathBuf>),
    /// Something chosen has no path: it is on a camera or phone, or no place on a disk at all.
    NoPath,
    /// Something was chosen, but Windows couldn't say what: its message.
    Failed(String),
}

fn message(e: &windows::core::Error) -> String {
    e.message().trim().to_string()
}

/// COM in a single-threaded apartment, as the dialog needs it, for as long as this lives.
struct Apartment;

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: plain COM initialization of the calling thread; balanced by `Drop` when it succeeds.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.ok()?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful `CoInitializeEx` of `enter` on this same thread, on which `show` keeps it.
        unsafe { CoUninitialize() };
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl OpenDialog {
    /// Show the dialog and wait for it: on a thread of its own, or on the window's, which then does nothing else until
    /// it closes. The error is Windows' message, and means that no dialog came up.
    pub fn show(&self) -> Result<Opened, String> {
        self.run().map_err(|e| message(&e))
    }

    fn run(&self) -> windows::core::Result<Opened> {
        let _apartment = Apartment::enter()?;
        // SAFETY: COM is initialized on this thread for longer than the dialog lives.
        let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
        self.set_up(&dialog)?;
        let parent = self.parent.map(|hwnd| HWND(hwnd as *mut core::ffi::c_void));
        // SAFETY: the dialog is a live COM object; a window that is gone by now makes the call fail.
        let shown = unsafe { dialog.Show(parent) };
        // SAFETY: the dialog is a live COM object, and is only asked once it was closed with a choice.
        answered(shown, || unsafe { dialog.GetResults() })
    }

    fn set_up(&self, dialog: &IFileOpenDialog) -> windows::core::Result<()> {
        if let Some((name, extensions)) = &self.filter {
            let name = wide(name);
            let patterns = wide(&extensions.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";"));
            let filter = COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(patterns.as_ptr()) };
            // SAFETY: the strings end in a NUL and outlive the call, which copies them.
            unsafe { dialog.SetFileTypes(&[filter]) }?;
        }
        if let Some(title) = &self.title {
            let title = wide(title);
            // SAFETY: as above.
            unsafe { dialog.SetTitle(PCWSTR(title.as_ptr())) }?;
        }
        if let Some(folder) = self.folder.as_deref().and_then(item_at) {
            // SAFETY: both are live COM objects.
            unsafe { dialog.SetFolder(&folder) }?;
        }
        let kind = match self.kind {
            OpenKind::File => return Ok(()),
            OpenKind::Files => FOS_ALLOWMULTISELECT,
            OpenKind::Folder => FOS_PICKFOLDERS,
        };
        // SAFETY: the dialog is a live COM object.
        unsafe { dialog.SetOptions(dialog.GetOptions()? | kind) }
    }
}

/// The file or folder at `path`, if there is one.
fn item_at(path: &Path) -> Option<IShellItem> {
    let path = wide(path.to_str()?);
    // SAFETY: the string ends in a NUL and outlives the call, which fails where COM isn't initialized.
    unsafe { SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None) }.ok()
}

/// What a dialog came to. An error after the user has chosen something is no reason to show another dialog: it is
/// [`Opened::Failed`].
fn answered(shown: windows::core::Result<()>, chosen: impl FnOnce() -> windows::core::Result<IShellItemArray>) -> windows::core::Result<Opened> {
    match shown {
        Ok(()) => Ok(chosen().and_then(|chosen| opened(&chosen)).unwrap_or_else(|e| Opened::Failed(message(&e)))),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(Opened::Cancelled),
        Err(e) => Err(e),
    }
}

/// The paths of what was chosen.
fn opened(chosen: &IShellItemArray) -> windows::core::Result<Opened> {
    // SAFETY: `chosen` is a live COM object.
    let count = unsafe { chosen.GetCount() }?;
    let mut paths = Vec::new();
    for at in 0..count {
        // SAFETY: as above, and the position is below the count.
        let item = unsafe { chosen.GetItemAt(at) }?;
        match path_of(&item) {
            Some(path) => paths.push(path),
            None => return Ok(Opened::NoPath),
        }
    }
    Ok(Opened::Paths(paths))
}

fn path_of(item: &IShellItem) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    // SAFETY: `item` is a live COM object. It refuses the name when it is no file or folder on a disk.
    let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok().filter(|name| !name.is_null())?;
    // SAFETY: a NUL-terminated string that the call allocated for us.
    let path = std::ffi::OsString::from_wide(unsafe { name.as_wide() });
    // SAFETY: allocated with CoTaskMemAlloc for the caller to free, and not used again.
    unsafe { CoTaskMemFree(Some(name.0 as *const core::ffi::c_void)) };
    Some(path.into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::SHCreateShellItemArrayFromShellItem;

    /// "This PC" has no path, as a photo on a phone has none.
    #[test]
    fn a_choice_without_a_path_is_told_from_one_with() {
        let _apartment = Apartment::enter().unwrap();
        let choose = |name: &str| {
            let item = item_at(Path::new(name)).unwrap();
            // SAFETY: `item` is a live COM object.
            let chosen: IShellItemArray = unsafe { SHCreateShellItemArrayFromShellItem(&item) }.unwrap();
            opened(&chosen).unwrap()
        };
        let folder = std::env::temp_dir().join(format!("lc-open-dialog-Ωé-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let Opened::Paths(paths) = choose(folder.to_str().unwrap()) else { panic!("a folder has a path") };
        assert_eq!(paths.iter().map(|p| p.file_name()).collect::<Vec<_>>(), [folder.file_name()]);
        std::fs::remove_dir(&folder).unwrap();
        assert_eq!(choose("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), Opened::NoPath);
    }

    /// A start folder that is gone doesn't keep the dialog from coming up.
    #[test]
    fn a_dialog_opens_in_the_folder_it_is_given() {
        let _apartment = Apartment::enter().unwrap();
        let opens_in = |folder: &Path| {
            // SAFETY: COM is initialized on this thread for longer than the dialog lives.
            let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.unwrap();
            OpenDialog { folder: Some(folder.to_path_buf()), ..Default::default() }.set_up(&dialog).unwrap();
            // SAFETY: the dialog is a live COM object.
            let folder = unsafe { dialog.GetFolder() }.ok().and_then(|item| path_of(&item))?;
            folder.file_name().map(std::ffi::OsStr::to_owned)
        };
        let folder = std::env::temp_dir().join(format!("lc-open-dialog-in-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(opens_in(&folder).as_deref(), folder.file_name());
        std::fs::remove_dir(&folder).unwrap();
        assert_ne!(opens_in(&folder).as_deref(), folder.file_name());
    }

    /// Only a dialog that never came up is an error (another one is shown then), not a choice that can't be read.
    #[test]
    fn a_choice_that_cannot_be_read_is_told_from_no_dialog() {
        use windows::Win32::Foundation::E_FAIL;
        let unread = || Err(E_FAIL.into());
        assert!(matches!(answered(Ok(()), unread), Ok(Opened::Failed(_))));
        assert_eq!(answered(Err(ERROR_CANCELLED.to_hresult().into()), unread), Ok(Opened::Cancelled));
        assert!(answered(Err(E_FAIL.into()), unread).is_err());
    }
}
