//! Browser storage, asynchronous: OPFS (Origin Private File System) when the page can write it
//! from the main thread (`FileSystemFileHandle.createWritable`), else IndexedDB. Used from the
//! window and from render workers alike. File keys are `/`-separated paths (OPFS directories or
//! IndexedDB string keys).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::panic::UnwindSafe;
use std::rc::Rc;

use js_sys::{Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{FileSystemDirectoryHandle, FileSystemFileHandle, FileSystemGetDirectoryOptions, FileSystemGetFileOptions, IdbDatabase};

const IDB_NAME: &str = "lightcraft";
const IDB_STORE: &str = "files";

#[derive(Clone)]
pub enum Backend {
    Opfs { root: FileSystemDirectoryHandle, pending_creates: Rc<RefCell<BTreeMap<String, PendingCreate>>> },
    Idb(IdbDatabase),
}

#[derive(Clone)]
pub struct PendingCreate {
    handle: FileSystemFileHandle,
    empty_modified: Option<f64>,
}

fn err(e: JsValue) -> String {
    e.as_string().or_else(|| e.dyn_ref::<js_sys::Error>().map(|e| String::from(e.message()))).unwrap_or_else(|| format!("{e:?}"))
}

/// Did an OPFS call fail because the entry doesn't exist (`NotFoundError`)? Any other failure
/// (security, type mismatch, an unreadable or evicted store) is an error, never "absent" (#1507).
fn not_found(e: &JsValue) -> bool {
    crate::files::is_not_found(dom_exception_name(e).as_deref())
}

/// Did opening an OPFS entry as a directory fail because there is no folder there: nothing at the
/// path, or a regular file of that name (`TypeMismatchError`)? See [`crate::files::means_no_folder`].
fn no_folder(e: &JsValue) -> bool {
    crate::files::means_no_folder(dom_exception_name(e).as_deref())
}

/// The `name` of a `DOMException` (`NotFoundError`, `TypeMismatchError`…), if `e` has one.
fn dom_exception_name(e: &JsValue) -> Option<String> {
    Reflect::get(e, &"name".into()).ok().and_then(|n| n.as_string())
}

/// `navigator.storage` in a window or a worker.
fn storage_manager() -> Option<web_sys::StorageManager> {
    let g = js_sys::global();
    let nav = Reflect::get(&g, &"navigator".into()).ok()?;
    let storage = Reflect::get(&nav, &"storage".into()).ok()?;
    (!storage.is_undefined()).then(|| storage.unchecked_into())
}

fn indexed_db() -> Option<web_sys::IdbFactory> {
    let f = Reflect::get(&js_sys::global(), &"indexedDB".into()).ok()?;
    (!f.is_undefined() && !f.is_null()).then(|| f.unchecked_into())
}

/// Can files be written through OPFS writable streams here?
fn opfs_writable() -> bool {
    let g = js_sys::global();
    Reflect::get(&g, &"FileSystemFileHandle".into())
        .ok()
        .filter(|c| !c.is_undefined())
        .and_then(|c| Reflect::get(&c, &"prototype".into()).ok())
        .and_then(|p| Reflect::get(&p, &"createWritable".into()).ok())
        .is_some_and(|f| f.is_function())
}

/// Handle the result while the transaction is active, so the handler can queue another request.
fn idb_request(
    req: &web_sys::IdbRequest,
    on_success: impl FnOnce(JsValue) -> Result<JsValue, JsValue> + Clone + UnwindSafe + 'static,
) -> js_sys::Promise {
    js_sys::Promise::new(&mut |resolve, reject| {
        let result_req = req.clone();
        let on_success = on_success.clone();
        let reject_result = reject.clone();
        let ok = Closure::once_into_js(move || match result_req.result().and_then(on_success) {
            Ok(v) => {
                let _ = resolve.call1(&JsValue::NULL, &v);
            }
            Err(e) => {
                let _ = reject_result.call1(&JsValue::NULL, &e);
            }
        });
        let fail = Closure::once_into_js(move |e: JsValue| {
            let _ = reject.call1(&JsValue::NULL, &e);
        });
        req.set_onsuccess(Some(ok.unchecked_ref()));
        req.set_onerror(Some(fail.unchecked_ref()));
    })
}

async fn idb_req(req: &web_sys::IdbRequest) -> Result<JsValue, String> {
    JsFuture::from(idb_request(req, Ok)).await.map_err(err)
}

/// Recovery lengths use array keys so they can never collide with file paths.
fn idb_size_key(path: &str) -> js_sys::Array {
    js_sys::Array::of1(&path.into())
}

/// Wait for the commit or abort. A request error may fire before the transaction has aborted.
async fn idb_done(tx: &web_sys::IdbTransaction, queued: Result<web_sys::IdbRequest, JsValue>) -> Result<(), String> {
    if let Err(e) = queued {
        // A synchronous exception does not abort earlier requests in the transaction.
        let _ = tx.abort();
        return Err(err(e));
    }
    let t1 = tx.clone();
    let p = js_sys::Promise::new(&mut |resolve, reject| {
        let ok = Closure::once_into_js(move || {
            let _ = resolve.call0(&JsValue::NULL);
        });
        let abort = Closure::once_into_js(move || {
            let _ = reject.call0(&JsValue::NULL);
        });
        t1.set_oncomplete(Some(ok.unchecked_ref()));
        t1.set_onabort(Some(abort.unchecked_ref()));
    });
    JsFuture::from(p).await.map(|_| ()).map_err(|_| {
        Reflect::get(tx.as_ref(), &"error".into())
            .ok()
            .and_then(|e| dom_exception_name(&e))
            .unwrap_or_else(|| "IndexedDB transaction aborted".to_string())
    })
}

impl Backend {
    /// OPFS if writable from here (unless `prefer_idb`), else IndexedDB.
    pub async fn open(prefer_idb: bool) -> Result<Backend, String> {
        if !prefer_idb
            && opfs_writable()
            && let Some(sm) = storage_manager()
        {
            match JsFuture::from(sm.get_directory()).await {
                Ok(root) => return Ok(Backend::Opfs { root: root.unchecked_into(), pending_creates: Rc::default() }),
                Err(e) => log::warn!("OPFS unavailable ({}); using IndexedDB", err(e)),
            }
        }
        Self::open_idb().await
    }

    async fn open_idb() -> Result<Backend, String> {
        let f = indexed_db().ok_or("no IndexedDB")?;
        let req = f.open_with_u32(IDB_NAME, 1).map_err(err)?;
        let upgrade = Closure::<dyn FnMut(web_sys::IdbVersionChangeEvent)>::new(move |e: web_sys::IdbVersionChangeEvent| {
            if let Some(db) = e.target().and_then(|t| t.dyn_into::<web_sys::IdbOpenDbRequest>().ok()).and_then(|r| r.result().ok()) {
                let db: IdbDatabase = db.unchecked_into();
                if !db.object_store_names().contains(IDB_STORE) {
                    let _ = db.create_object_store(IDB_STORE);
                }
            }
        });
        req.set_onupgradeneeded(Some(upgrade.as_ref().unchecked_ref()));
        let db = idb_req(&req).await?;
        drop(upgrade);
        Ok(Backend::Idb(db.unchecked_into()))
    }

    /// "opfs" or "idb" (workers open the same kind).
    pub fn kind(&self) -> &'static str {
        match self {
            Backend::Opfs { .. } => "opfs",
            Backend::Idb(_) => "idb",
        }
    }

    /// The directory holding `path`'s last component (created when `create`).
    async fn parent(root: &FileSystemDirectoryHandle, path: &str, create: bool) -> Result<Option<(FileSystemDirectoryHandle, String)>, String> {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let name = parts.pop().ok_or("empty path")?.to_string();
        let mut dir = root.clone();
        for p in parts {
            let opts = FileSystemGetDirectoryOptions::new();
            opts.set_create(create);
            match JsFuture::from(dir.get_directory_handle_with_options(p, &opts)).await {
                Ok(d) => dir = d.unchecked_into(),
                Err(e) if !create && not_found(&e) => return Ok(None),
                Err(e) => return Err(err(e)),
            }
        }
        Ok(Some((dir, name)))
    }

    async fn opfs_file(root: &FileSystemDirectoryHandle, path: &str, create: bool) -> Result<Option<FileSystemFileHandle>, String> {
        let Some((dir, name)) = Self::parent(root, path, create).await? else { return Ok(None) };
        let opts = FileSystemGetFileOptions::new();
        opts.set_create(create);
        match JsFuture::from(dir.get_file_handle_with_options(&name, &opts)).await {
            Ok(h) => Ok(Some(h.unchecked_into())),
            Err(e) if !create && not_found(&e) => Ok(None),
            Err(e) => Err(err(e)),
        }
    }

    fn idb_store(db: &IdbDatabase, write: bool) -> Result<(web_sys::IdbTransaction, web_sys::IdbObjectStore), String> {
        let mode = if write { web_sys::IdbTransactionMode::Readwrite } else { web_sys::IdbTransactionMode::Readonly };
        let tx = db.transaction_with_str_and_mode(IDB_STORE, mode).map_err(err)?;
        let store = tx.object_store(IDB_STORE).map_err(err)?;
        Ok((tx, store))
    }

    /// A whole file, or `None` if it doesn't exist.
    pub async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        self.read_with_limit(path, None).await
    }

    /// With a byte limit, return `None` if the size is unknown or exceeds the limit.
    pub async fn read_with_limit(&self, path: &str, max_bytes: Option<usize>) -> Result<Option<Vec<u8>>, String> {
        match self {
            Backend::Opfs { root, .. } => {
                let Some(h) = Self::opfs_file(root, path, false).await? else { return Ok(None) };
                let file: web_sys::File = JsFuture::from(h.get_file()).await.map_err(err)?.unchecked_into();
                if max_bytes.is_some_and(|limit| file.size() > limit as f64) {
                    return Ok(None);
                }
                if path.starts_with("originals/") {
                    crate::store::check_original_size(file.size()).map_err(|e| format!("{path}: {e}"))?;
                }
                let buf = JsFuture::from(file.array_buffer()).await.map_err(err)?;
                crate::store::copy_browser_bytes(&Uint8Array::new(&buf)).map(Some)
            }
            Backend::Idb(db) => {
                let (_tx, store) = Self::idb_store(db, false)?;
                let v = if let Some(limit) = max_bytes {
                    let size = store.get(idb_size_key(path).as_ref()).map_err(err)?;
                    let key = JsValue::from_str(path);
                    let read = idb_request(&size, move |size| {
                        if size.as_f64().is_some_and(|n| n.fract() == 0.0 && (0.0..=limit as f64).contains(&n)) {
                            let req = store.get(&key)?;
                            Ok(idb_request(&req, Ok).into())
                        } else {
                            Ok(JsValue::UNDEFINED)
                        }
                    });
                    JsFuture::from(read).await.map_err(err)?
                } else {
                    idb_req(&store.get(&path.into()).map_err(err)?).await?
                };
                if v.is_undefined() || v.is_null() {
                    return Ok(None);
                }
                if let Some(blob) = v.dyn_ref::<web_sys::Blob>() {
                    if max_bytes.is_some_and(|limit| blob.size() > limit as f64) {
                        return Ok(None);
                    }
                    if path.starts_with("originals/") {
                        crate::store::check_original_size(blob.size())?;
                    }
                    let buffer = JsFuture::from(blob.array_buffer()).await.map_err(err)?;
                    return crate::store::copy_browser_bytes(&Uint8Array::new(&buffer)).map(Some);
                }
                if path.starts_with("originals/") {
                    let size = Reflect::get(&v, &"byteLength".into()).map_err(err)?.as_f64().ok_or("invalid stored original buffer")?;
                    crate::store::check_original_size(size).map_err(|e| format!("{path}: {e}"))?;
                }
                let bytes = Uint8Array::new(&v);
                if max_bytes.is_some_and(|limit| bytes.length() as usize > limit) {
                    return Ok(None);
                }
                crate::store::copy_browser_bytes(&bytes).map(Some)
            }
        }
    }

    /// An original as a browser-managed Blob, without copying its payload into WASM memory.
    pub async fn read_original_blob(&self, path: &str) -> Result<Option<web_sys::Blob>, String> {
        match self {
            Backend::Opfs { root, .. } => {
                let Some(h) = Self::opfs_file(root, path, false).await? else { return Ok(None) };
                Ok(Some(JsFuture::from(h.get_file()).await.map_err(err)?.unchecked_into()))
            }
            Backend::Idb(db) => {
                let (_tx, store) = Self::idb_store(db, false)?;
                let value = idb_req(&store.get(&path.into()).map_err(err)?).await?;
                if value.is_null() || value.is_undefined() {
                    return Ok(None);
                }
                if let Some(blob) = value.dyn_ref::<web_sys::Blob>() {
                    return Ok(Some(blob.clone()));
                }
                // Older builds stored Uint8Arrays instead of Blobs.
                web_sys::Blob::new_with_u8_array_sequence(&js_sys::Array::of1(&value)).map(Some).map_err(err)
            }
        }
    }

    /// Store an original from its Blob without materialising the whole file in WASM.
    pub async fn write_original_blob(&self, path: &str, blob: &web_sys::Blob) -> Result<(), String> {
        match self {
            Backend::Opfs { root, .. } => {
                let h = Self::opfs_file(root, path, true).await?.ok_or("can't create original")?;
                let w: web_sys::FileSystemWritableFileStream = JsFuture::from(h.create_writable()).await.map_err(err)?.unchecked_into();
                let result = match w.write_with_blob(blob) {
                    Ok(promise) => JsFuture::from(promise).await.map(|_| ()).map_err(err),
                    Err(e) => Err(err(e)),
                };
                match result {
                    Ok(()) => JsFuture::from(w.close()).await.map(|_| ()).map_err(err),
                    Err(e) => {
                        if let Err(abort) = JsFuture::from(w.abort()).await {
                            log::warn!("aborting original write: {abort:?}");
                        }
                        Err(e)
                    }
                }
            }
            Backend::Idb(db) => {
                let (tx, store) = Self::idb_store(db, true)?;
                let queued = store.put_with_key(blob, &path.into()).and_then(|_| store.delete(idb_size_key(path).as_ref()));
                idb_done(&tx, queued).await
            }
        }
    }

    /// Replace a file atomically (OPFS: the writable's swap file is committed on close).
    pub async fn write(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.write_at(path, None, data).await
    }

    /// Keep a recovery copy without replacing an entry that appeared after start-up.
    /// The library flush serializes creates and keeps the failed operation queued under its path.
    pub async fn create(&self, path: &str, data: &[u8]) -> Result<(), String> {
        if !crate::safety::tab_lock_held() {
            return Err(crate::files::RECOVERY_LOCK_REQUIRED.into());
        }
        match self {
            Backend::Opfs { root, pending_creates } => Self::opfs_create(root, pending_creates, path, data).await,
            Backend::Idb(db) => {
                let (tx, store) = Self::idb_store(db, true)?;
                let size = JsValue::from_f64(data.len() as f64);
                let queued =
                    store.add_with_key(&Uint8Array::from(data), &path.into()).and_then(|_| store.put_with_key(&size, idb_size_key(path).as_ref()));
                idb_done(&tx, queued).await
            }
        }
    }

    /// Keep an optional recovery copy. Only this attempt's unchanged empty OPFS entry may be
    /// removed on failure. IndexedDB creates the copy and size record in one transaction.
    pub async fn create_once(&self, path: &str, data: &[u8]) -> Result<(), String> {
        let Backend::Opfs { root, .. } = self else { return self.create(path, data).await };
        if !crate::safety::tab_lock_held() {
            return Err(crate::files::RECOVERY_LOCK_REQUIRED.into());
        }
        let pending = RefCell::default();
        let result = Self::opfs_create(root, &pending, path, data).await;
        if result.is_err()
            && let Some(attempt) = pending.into_inner().remove(path)
            && let Err(e) = Self::remove_empty_attempt(root, path, attempt).await
        {
            log::warn!("couldn't remove the empty recovery copy at {path}: {e}");
        }
        result
    }

    async fn remove_empty_attempt(root: &FileSystemDirectoryHandle, path: &str, attempt: PendingCreate) -> Result<(), String> {
        let Some(modified) = attempt.empty_modified else { return Ok(()) };
        let Some((dir, name)) = Self::parent(root, path, false).await? else { return Ok(()) };
        let current: FileSystemFileHandle = JsFuture::from(dir.get_file_handle(&name)).await.map_err(err)?.unchecked_into();
        let same = JsFuture::from(attempt.handle.is_same_entry(&current)).await.map_err(err)?;
        if same.as_bool() == Some(true) {
            let file: web_sys::File = JsFuture::from(current.get_file()).await.map_err(err)?.unchecked_into();
            // OPFS removes by name. Keep the lock through verification and removal, and use
            // the directory that provided the verified handle.
            if file.size() == 0.0 && file.last_modified() == modified && crate::safety::tab_lock_held() {
                JsFuture::from(dir.remove_entry(&name)).await.map_err(err)?;
            }
        }
        Ok(())
    }

    async fn opfs_create(
        root: &FileSystemDirectoryHandle,
        pending: &RefCell<BTreeMap<String, PendingCreate>>,
        path: &str,
        data: &[u8],
    ) -> Result<(), String> {
        use crate::files::{OpfsCreateRetry, opfs_create_retry};

        // The page lock covers the absence check and create, which OPFS can't do in one step.
        let collision = || format!("{path} already exists");
        let mut attempt = if let Some(current) = Self::opfs_file(root, path, false).await? {
            let attempt = pending.borrow().get(path).cloned().ok_or_else(collision)?;
            let same = JsFuture::from(attempt.handle.is_same_entry(&current)).await.map_err(err)?;
            if same.as_bool() != Some(true) {
                pending.borrow_mut().remove(path);
                return Err(collision());
            }

            attempt
        } else {
            pending.borrow_mut().remove(path);
            let handle = Self::opfs_file(root, path, true).await?.ok_or("can't create file")?;
            // Keep the handle even if the first metadata read fails.
            let attempt = PendingCreate { handle, empty_modified: None };
            pending.borrow_mut().insert(path.to_string(), attempt.clone());
            attempt
        };

        // isSameEntry can compare locators. Also check that the empty entry hasn't changed.
        let file: web_sys::File = JsFuture::from(attempt.handle.get_file()).await.map_err(err)?.unchecked_into();
        match opfs_create_retry(&mut attempt.empty_modified, file.last_modified(), file.size(), data, async || {
            let buf = JsFuture::from(file.array_buffer()).await.map_err(err)?;
            Ok(Uint8Array::new(&buf).to_vec())
        })
        .await?
        {
            OpfsCreateRetry::Write => {}
            OpfsCreateRetry::Committed => {
                pending.borrow_mut().remove(path);
                return Ok(());
            }
            OpfsCreateRetry::Collision => {
                pending.borrow_mut().remove(path);
                return Err(collision());
            }
        }
        // Retain the original empty timestamp if the stream write needs another retry.
        let handle = attempt.handle.clone();
        pending.borrow_mut().insert(path.to_string(), attempt);
        Self::opfs_write(&handle, None, data).await?;
        pending.borrow_mut().remove(path);
        Ok(())
    }

    async fn opfs_write(handle: &FileSystemFileHandle, offset: Option<usize>, data: &[u8]) -> Result<(), String> {
        let opts = web_sys::FileSystemCreateWritableOptions::new();
        opts.set_keep_existing_data(offset.is_some());
        let w: web_sys::FileSystemWritableFileStream =
            JsFuture::from(handle.create_writable_with_options(&opts)).await.map_err(err)?.unchecked_into();
        let res = async {
            if let Some(off) = offset {
                JsFuture::from(w.truncate_with_f64(off as f64).map_err(err)?).await.map_err(err)?;
                JsFuture::from(w.seek_with_f64(off as f64).map_err(err)?).await.map_err(err)?;
            }
            JsFuture::from(w.write_with_js_u8_array(&Uint8Array::from(data)).map_err(err)?).await.map_err(err)?;
            Ok::<(), String>(())
        }
        .await;
        match res {
            Ok(()) => JsFuture::from(w.close()).await.map(|_| ()).map_err(err),
            Err(e) => {
                let _ = JsFuture::from(w.abort()).await;
                Err(e)
            }
        }
    }

    /// Write `data` at `offset` keeping the bytes before it (`None`: replace the file). Atomic.
    pub async fn write_at(&self, path: &str, offset: Option<usize>, data: &[u8]) -> Result<(), String> {
        match self {
            Backend::Opfs { root, .. } => {
                let h = Self::opfs_file(root, path, true).await?.ok_or("can't create file")?;
                Self::opfs_write(&h, offset, data).await
            }
            Backend::Idb(db) => {
                let (tx, store) = Self::idb_store(db, true)?;
                let value = match offset {
                    // read-modify-write inside one transaction
                    Some(off) => {
                        let old = idb_req(&store.get(&path.into()).map_err(err)?).await?;
                        let mut v = if old.is_undefined() || old.is_null() { Vec::new() } else { Uint8Array::new(&old).to_vec() };
                        v.truncate(off);
                        v.extend_from_slice(data);
                        Uint8Array::from(&v[..])
                    }
                    None => Uint8Array::from(data),
                };
                let queued = store.put_with_key(&value, &path.into()).and_then(|_| store.delete(idb_size_key(path).as_ref()));
                idb_done(&tx, queued).await
            }
        }
    }

    /// Is there a file at `path`?
    pub async fn exists(&self, path: &str) -> Result<bool, String> {
        match self {
            Backend::Opfs { root, .. } => Ok(Self::opfs_file(root, path, false).await?.is_some()),
            Backend::Idb(db) => {
                let (_tx, store) = Self::idb_store(db, false)?;
                let n = idb_req(&store.count_with_key(&path.into()).map_err(err)?).await?;
                Ok(n.as_f64().is_some_and(|n| n > 0.0))
            }
        }
    }

    pub async fn remove(&self, path: &str) -> Result<(), String> {
        match self {
            Backend::Opfs { root, .. } => {
                let Some((dir, name)) = Self::parent(root, path, false).await? else { return Ok(()) };
                match JsFuture::from(dir.remove_entry(&name)).await {
                    Ok(_) => Ok(()),
                    Err(e) if not_found(&e) => Ok(()),
                    Err(e) => Err(err(e)),
                }
            }
            Backend::Idb(db) => {
                let (tx, store) = Self::idb_store(db, true)?;
                let queued = store.delete(&path.into()).and_then(|_| store.delete(idb_size_key(path).as_ref()));
                idb_done(&tx, queued).await
            }
        }
    }

    /// Is there a folder at `path`? A regular file of the same name is not a folder:
    /// OPFS says so with a type mismatch when the entry is opened as a directory, and
    /// IndexedDB holds folders only as keys under `path/`, so a lone `path` key is a
    /// file. A missing entry is not a folder either; any other failure is an error,
    /// never "absent" (#1507).
    pub async fn is_folder(&self, path: &str) -> Result<bool, String> {
        match self {
            Backend::Opfs { root, .. } => {
                let mut dir = root.clone();
                for p in path.split('/').filter(|p| !p.is_empty()) {
                    let opts = FileSystemGetDirectoryOptions::new();
                    opts.set_create(false);
                    match JsFuture::from(dir.get_directory_handle_with_options(p, &opts)).await {
                        Ok(d) => dir = d.unchecked_into(),
                        Err(e) if no_folder(&e) => return Ok(false),
                        Err(e) => return Err(err(e)),
                    }
                }
                Ok(true)
            }
            Backend::Idb(db) => {
                let (_tx, store) = Self::idb_store(db, false)?;
                let prefix = format!("{path}/");
                // every key under `prefix`, and no other key (see `key_range_end` and its test)
                let upper = crate::files::key_range_end(&prefix);
                let range = web_sys::IdbKeyRange::bound_with_lower_open_and_upper_open(&prefix.as_str().into(), &upper.as_str().into(), false, true)
                    .map_err(err)?;
                let keys = idb_req(&store.get_all_keys_with_key_and_limit(&range, 1).map_err(err)?).await?;
                let arr: js_sys::Array = keys.unchecked_into();
                Ok(arr.length() > 0)
            }
        }
    }

    /// Names of the files directly inside `dir`.
    pub async fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        match self {
            Backend::Opfs { root, .. } => {
                // `parent` of a child path is `dir` itself
                let Some((handle, _)) = Self::parent(root, &format!("{dir}/-"), false).await? else { return Ok(Vec::new()) };
                dir_keys(&handle).await
            }
            Backend::Idb(db) => {
                let (_tx, store) = Self::idb_store(db, false)?;
                let prefix = format!("{dir}/");
                let range = web_sys::IdbKeyRange::bound(&prefix.as_str().into(), &format!("{prefix}\u{ffff}").into()).map_err(err)?;
                let keys = idb_req(&store.get_all_keys_with_key(&range).map_err(err)?).await?;
                let arr: js_sys::Array = keys.unchecked_into();
                Ok(arr
                    .iter()
                    .filter_map(|k| k.as_string())
                    .filter_map(|k| k.strip_prefix(&prefix).filter(|r| !r.contains('/')).map(str::to_string))
                    .collect())
            }
        }
    }

    /// Delete everything (the "reset" escape hatch: `?reset` in the URL).
    pub async fn clear(&self) -> Result<(), String> {
        match self {
            Backend::Opfs { root, .. } => {
                for name in dir_keys(root).await? {
                    let opts = web_sys::FileSystemRemoveOptions::new();
                    opts.set_recursive(true);
                    JsFuture::from(root.remove_entry_with_options(&name, &opts)).await.map_err(err)?;
                }
                Ok(())
            }
            Backend::Idb(db) => {
                let (tx, store) = Self::idb_store(db, true)?;
                idb_done(&tx, store.clear()).await
            }
        }
    }
}

/// Names of the entries in an OPFS directory.
async fn dir_keys(dir: &FileSystemDirectoryHandle) -> Result<Vec<String>, String> {
    let keys = dir.keys();
    let mut out = Vec::new();
    loop {
        let next = JsFuture::from(keys.next().map_err(err)?).await.map_err(err)?;
        if Reflect::get(&next, &"done".into()).ok().is_some_and(|d| d.is_truthy()) {
            break;
        }
        if let Some(k) = Reflect::get(&next, &"value".into()).ok().and_then(|v| v.as_string()) {
            out.push(k);
        }
    }
    Ok(out)
}

/// Ask the browser not to evict our storage under pressure; `on_result(granted)` once known
/// (`false` also when the browser has no storage manager).
pub fn request_persistence(on_result: impl FnOnce(bool) + 'static) {
    let Some(sm) = storage_manager() else {
        on_result(false);
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        // already persistent: nothing to ask
        let already = match sm.persisted() {
            Ok(p) => JsFuture::from(p).await.ok().is_some_and(|v| v.is_truthy()),
            Err(_) => false,
        };
        let granted = already
            || match sm.persist() {
                Ok(p) => JsFuture::from(p).await.ok().is_some_and(|v| v.is_truthy()),
                Err(_) => false,
            };
        log::info!("lightcraft: persistent storage {}", if granted { "granted" } else { "not granted" });
        on_result(granted);
    });
}
