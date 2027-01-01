//! macOS: PhotoKit, the framework apps reach the Photos library through. Every `unsafe` block is a
//! call into that framework (or Foundation); the module's functions are safe.
//!
//! Threading: PhotoKit takes calls from any thread and answers on queues of its own, so each
//! function here sends its request and waits for the answer on a channel ([`recv`]), with a time
//! limit: a Photos that never answers is an error and not a hang. A caller on the main thread
//! waits by running its run loop, so answers that come on the main queue still arrive.
//!
//! PhotoKit's objects are not marked as safe to share, so none leaves this module, and each is used
//! by one thread at a time: the thread that made it, a change block Photos runs while that thread
//! waits, or a completion block that hands it back to the waiting thread.
#![allow(unsafe_code)]

use std::path::Path;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AnyThread, ClassType, sel};
use objc2_foundation::{
    NSArray, NSBundle, NSData, NSDate, NSDictionary, NSError, NSFastEnumeration, NSObjectProtocol, NSRunLoop, NSString, NSThread, NSURL,
};
use objc2_photos::{
    PHAccessLevel, PHAdjustmentData, PHAsset, PHAssetChangeRequest, PHAssetCollection, PHAssetCollectionChangeRequest, PHAssetCollectionSubtype,
    PHAssetCollectionType, PHAssetCreationRequest, PHAssetResourceType, PHAuthorizationStatus, PHContentEditingInput,
    PHContentEditingInputRequestOptions, PHContentEditingOutput, PHObjectPlaceholder, PHPhotoLibrary,
};
use objc2_uniform_type_identifiers::UTTypeHEIC;

use crate::{Access, Error, Replacement};

/// The `Info.plist` key of the text macOS shows when it asks for the Photos library.
const USAGE_KEY: &str = "NSPhotoLibraryUsageDescription";
/// How long the user's answer to macOS's permission question is waited for. The question stays on
/// screen after that; the next call finds the answer.
const ANSWER_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long a change may take: a deletion waits for the user to confirm it.
const CHANGE_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long Photos may take to hand over a picture for replacing (it may download it from iCloud first).
const INPUT_WAIT: Duration = Duration::from_secs(5 * 60);
/// How the content LightCraft gives a picture is labelled in Photos' record of the edit.
const ADJUSTMENT_FORMAT: &str = "ai.storyteller.lightcraft.sync";
const ADJUSTMENT_VERSION: &str = "1";
/// PhotoKit's error codes (`PHPhotosError`) that have a meaning of their own here.
const USER_CANCELLED: isize = 3072;
const ACCESS_DENIED: [isize; 2] = [3311, 3310];

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An `NSError` as this crate's error.
fn error(e: &NSError) -> Error {
    let code = e.code();
    if code == USER_CANCELLED {
        return Error::Refused;
    }
    if ACCESS_DENIED.contains(&code) {
        return Error::NoAccess(Access::Denied);
    }
    Error::Photos(format!("{} ({} {code})", e.localizedDescription(), e.domain()))
}

/// Wait for `rx` up to `limit`. On the main thread the run loop runs meanwhile, so blocks sent to
/// the main queue are served.
fn recv<T>(rx: &Receiver<T>, limit: Duration) -> Result<T, Error> {
    if !NSThread::isMainThread_class() {
        return rx.recv_timeout(limit).map_err(|e| match e {
            RecvTimeoutError::Timeout => Error::Timeout,
            RecvTimeoutError::Disconnected => Error::Photos("Photos dropped the request without answering".into()),
        });
    }
    let end = Instant::now() + limit;
    loop {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(TryRecvError::Disconnected) => return Err(Error::Photos("Photos dropped the request without answering".into())),
            Err(TryRecvError::Empty) if Instant::now() >= end => return Err(Error::Timeout),
            Err(TryRecvError::Empty) => NSRunLoop::mainRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05)),
        }
    }
}

/// `Err` when this program has no text for macOS's permission question: asking without it ends the
/// program.
fn packaged() -> Result<(), Error> {
    let text = NSBundle::mainBundle().objectForInfoDictionaryKey(&ns(USAGE_KEY));
    if text.is_some() { Ok(()) } else { Err(Error::NotPackaged) }
}

fn status() -> Access {
    // SAFETY: a class method that reads the stored answer; it takes an enum by value.
    let s = unsafe { PHPhotoLibrary::authorizationStatusForAccessLevel(PHAccessLevel::ReadWrite) };
    access_of(s)
}

fn access_of(s: PHAuthorizationStatus) -> Access {
    match s {
        PHAuthorizationStatus::NotDetermined => Access::NotAsked,
        PHAuthorizationStatus::Authorized => Access::Allowed,
        PHAuthorizationStatus::Restricted => Access::Restricted,
        // (Limited: some pictures only, which can't hold what LightCraft adds and replaces)
        _ => Access::Denied,
    }
}

pub(crate) fn access() -> Result<Access, Error> {
    packaged()?;
    Ok(status())
}

pub(crate) fn request_access() -> Result<Access, Error> {
    packaged()?;
    let now = status();
    if now != Access::NotAsked {
        return Ok(now);
    }
    let (tx, rx) = mpsc::channel();
    let answered = RcBlock::new(move |s: PHAuthorizationStatus| {
        let _ = tx.send(access_of(s));
    });
    // SAFETY: the framework copies the block and calls it once, on a queue of its own; the block
    // owns everything it uses (a channel sender).
    unsafe { PHPhotoLibrary::requestAuthorizationForAccessLevel_handler(PHAccessLevel::ReadWrite, &answered) };
    recv(&rx, ANSWER_WAIT)
}

/// `Err` unless the app may use the whole library.
fn allowed() -> Result<(), Error> {
    match access()? {
        Access::Allowed => Ok(()),
        other => Err(Error::NoAccess(other)),
    }
}

/// Run `changes` as one change to the library and wait for it. Photos calls `changes` once, on a
/// queue of its own, while this thread waits.
fn perform(changes: impl Fn() + 'static) -> Result<(), Error> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(changes);
    let done = RcBlock::new(move |ok: Bool, e: *mut NSError| {
        // SAFETY: `e` is null or an `NSError` valid for the length of this call.
        let failed = unsafe { e.as_ref() }.map(error);
        let _ = tx.send(match (ok.as_bool(), failed) {
            (true, _) => Ok(()),
            (false, Some(e)) => Err(e),
            (false, None) => Err(Error::Photos("the change failed".into())),
        });
    });
    // SAFETY: the shared library object; `block` is a valid block that Photos copies, and `done` is
    // called once when the change is over. Both own what they use.
    unsafe { PHPhotoLibrary::sharedPhotoLibrary().performChanges_completionHandler(RcBlock::as_ptr(&block), Some(&done)) };
    // (no answer, or a dropped one: the change may still be made)
    recv(&rx, CHANGE_WAIT).map_err(|_| Error::Timeout)?
}

fn id_list(ids: &[String]) -> Retained<NSArray<NSString>> {
    let ids: Vec<Retained<NSString>> = ids.iter().map(|id| ns(id)).collect();
    NSArray::from_retained_slice(&ids)
}

/// The pictures with these ids that are in the library.
fn assets(ids: &[String]) -> Vec<Retained<PHAsset>> {
    if ids.is_empty() {
        return Vec::new();
    }
    // SAFETY: a fetch by ids with default options; the result is an immutable list read here.
    unsafe {
        let found = PHAsset::fetchAssetsWithLocalIdentifiers_options(&id_list(ids), None);
        (0..found.count()).map(|i| found.objectAtIndex(i)).collect()
    }
}

fn asset_id(a: &PHAsset) -> String {
    // SAFETY: a property getter without arguments.
    unsafe { a.localIdentifier() }.to_string()
}

pub(crate) fn present(ids: &[String]) -> Result<Vec<bool>, Error> {
    allowed()?;
    let found: std::collections::HashSet<String> = assets(ids).iter().map(|a| asset_id(a)).collect();
    Ok(ids.iter().map(|id| found.contains(id)).collect())
}

fn album_with_id(id: &str) -> Option<Retained<PHAssetCollection>> {
    // SAFETY: a fetch by id with default options.
    unsafe { PHAssetCollection::fetchAssetCollectionsWithLocalIdentifiers_options(&id_list(&[id.to_string()]), None).firstObject() }
}

fn album_named(title: &str) -> Option<String> {
    // SAFETY: a fetch of the user's own albums with default options; titles and ids are property getters.
    unsafe {
        let albums = PHAssetCollection::fetchAssetCollectionsWithType_subtype_options(
            PHAssetCollectionType::Album,
            PHAssetCollectionSubtype::AlbumRegular,
            None,
        );
        (0..albums.count())
            .map(|i| albums.objectAtIndex(i))
            .find(|a| a.localizedTitle().is_some_and(|t| t.to_string() == title))
            .map(|a| a.localIdentifier().to_string())
    }
}

pub(crate) fn album(known: Option<&str>, title: &str) -> Result<String, Error> {
    allowed()?;
    if let Some(id) = known
        && album_with_id(id).is_some()
    {
        return Ok(id.to_string());
    }
    if let Some(id) = album_named(title) {
        return Ok(id);
    }
    let made = Arc::new(Mutex::new(None));
    let (slot, title) = (made.clone(), ns(title));
    perform(move || {
        // SAFETY: inside a change block, as these requests require; the placeholder's id is the album's from then on.
        let id = unsafe {
            let request = PHAssetCollectionChangeRequest::creationRequestForAssetCollectionWithTitle(&title);
            request.placeholderForCreatedAssetCollection().localIdentifier()
        };
        *lock(&slot) = Some(id.to_string());
    })?;
    lock(&made).take().ok_or_else(|| Error::Photos("the album was not made".into()))
}

pub(crate) fn add(file: &Path, album: Option<&str>) -> Result<String, Error> {
    allowed()?;
    let size = std::fs::metadata(file).map_err(|e| Error::File(format!("{}: {e}", file.display())))?.len();
    if size == 0 {
        return Err(Error::File(format!("{}: the file is empty", file.display())));
    }
    let path = file.to_str().ok_or_else(|| Error::File(format!("{}: the path is not text", file.display())))?;
    let url = NSURL::fileURLWithPath(&ns(path));
    // (an album deleted in Photos meanwhile: the picture is added all the same)
    let album = album.and_then(album_with_id);
    let made = Arc::new(Mutex::new(None));
    let slot = made.clone();
    perform(move || {
        // SAFETY: inside a change block, as these requests require. The file URL and the album are
        // owned by the block; the placeholder stands for the new picture until the change is done.
        let id = unsafe {
            let request = PHAssetCreationRequest::creationRequestForAsset();
            request.addResourceWithType_fileURL_options(PHAssetResourceType::Photo, &url, None);
            let Some(placeholder) = request.placeholderForCreatedAsset() else { return };
            if let Some(album) = &album
                && let Some(into) = PHAssetCollectionChangeRequest::changeRequestForAssetCollection(album)
            {
                let one: Retained<NSArray<PHObjectPlaceholder>> = NSArray::from_retained_slice(std::slice::from_ref(&placeholder));
                into.addAssets(ProtocolObject::<dyn NSFastEnumeration>::from_ref(&*one));
            }
            placeholder.localIdentifier()
        };
        *lock(&slot) = Some(id.to_string());
    })?;
    lock(&made).take().ok_or_else(|| Error::Photos("the picture was not added".into()))
}

/// A PhotoKit object on its way from the completion block that received it to the thread waiting
/// for it in [`recv`].
struct Handed<T>(Retained<T>);

// SAFETY: one thread at a time uses the object. The completion block only retains it and sends it;
// from then on the receiving thread alone holds it. The objects handed over this way (an editing
// input) are values Photos made for the caller, tied to no thread or run loop.
unsafe impl<T> Send for Handed<T> {}

/// What Photos hands over to replace a picture's content, or why it didn't.
fn editing_input(asset: &PHAsset) -> Result<Retained<PHContentEditingInput>, Error> {
    // SAFETY: a new options object; the block it copies owns nothing and says LightCraft can
    // replace content whatever edit came before.
    let options = unsafe {
        let options = PHContentEditingInputRequestOptions::new();
        options.setNetworkAccessAllowed(true);
        options.setCanHandleAdjustmentData(&RcBlock::new(|_: NonNull<PHAdjustmentData>| Bool::YES));
        options
    };
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |input: *mut PHContentEditingInput, _info: NonNull<NSDictionary>| {
        // SAFETY: `input` is null or a valid object, retained here to outlive the call.
        let _ = tx.send(unsafe { Retained::retain(input) }.map(Handed));
    });
    // SAFETY: Photos copies the block and calls it once with the input (or null on failure).
    unsafe { asset.requestContentEditingInputWithOptions_completionHandler(Some(&options), &done) };
    recv(&rx, INPUT_WAIT)?.map(|h| h.0).ok_or_else(|| Error::Photos("Photos couldn't hand over the picture to replace".into()))
}

/// Photos' record of an edit that puts the content of `file` in place: where the content came from.
fn edit_output(input: &PHContentEditingInput, file: &Path) -> Result<Retained<PHContentEditingOutput>, Error> {
    let heic = file.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("heic") || e.eq_ignore_ascii_case("heif"));
    // SAFETY: the designated initializer with a valid input.
    let output = unsafe { PHContentEditingOutput::initWithContentEditingInput(PHContentEditingOutput::alloc(), input) };
    let place = if heic {
        if !output.respondsToSelector(sel!(renderedContentURLForType:error:)) {
            return Err(Error::Photos("this version of macOS takes only JPEG for a replaced picture".into()));
        }
        // SAFETY: checked above that this macOS has the method; `UTTypeHEIC` is a system constant.
        unsafe { output.renderedContentURLForType_error(UTTypeHEIC) }.map_err(|e| error(&e))?
    } else {
        // SAFETY: a property getter without arguments.
        unsafe { output.renderedContentURL() }
    };
    let to = place.path().ok_or_else(|| Error::Photos("Photos gave no place for the new content".into()))?.to_string();
    std::fs::copy(file, &to).map_err(|e| Error::File(format!("{}: {e}", file.display())))?;
    let note = NSData::with_bytes(b"{}");
    // SAFETY: the designated initializer with valid strings and data; the output keeps the record.
    unsafe {
        let record = PHAdjustmentData::initWithFormatIdentifier_formatVersion_data(
            PHAdjustmentData::alloc(),
            &ns(ADJUSTMENT_FORMAT),
            &ns(ADJUSTMENT_VERSION),
            &note,
        );
        output.setAdjustmentData(Some(&record));
    }
    Ok(output)
}

/// Whether this macOS has the method that gives a HEIC picture its place ([`edit_output`]).
pub(crate) fn takes_heic() -> bool {
    PHContentEditingOutput::class().instance_method(sel!(renderedContentURLForType:error:)).is_some()
}

pub(crate) fn replace(items: &[Replacement]) -> Result<(), Error> {
    allowed()?;
    if items.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
    let found = assets(&ids);
    let mut edits = Vec::with_capacity(items.len());
    for item in items {
        let asset = found.iter().find(|a| asset_id(a) == item.id).ok_or_else(|| Error::Gone(item.id.clone()))?;
        let input = editing_input(asset)?;
        edits.push((asset.clone(), edit_output(&input, &item.file)?));
    }
    perform(move || {
        for (asset, output) in &edits {
            // SAFETY: inside a change block, as the request requires; the picture and its new content are owned by the block.
            unsafe { PHAssetChangeRequest::changeRequestForAsset(asset).setContentEditingOutput(Some(output)) };
        }
    })
}

pub(crate) fn delete(ids: &[String]) -> Result<(), Error> {
    allowed()?;
    let found = assets(ids);
    if found.is_empty() {
        return Ok(());
    }
    let list = NSArray::from_retained_slice(&found);
    perform(move || {
        // SAFETY: inside a change block, as the request requires; the list is owned by the block.
        unsafe { PHAssetChangeRequest::deleteAssets(ProtocolObject::<dyn NSFastEnumeration>::from_ref(&*list)) };
    })
}
