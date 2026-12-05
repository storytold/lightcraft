//! Live content evidence for the UI's worker plan. It never crosses the JSON command boundary.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;

use super::{FindCandidate, FindPlan, MatchBy, commit_find, hash_reader};
use crate::{Result, Session};
use serde_json::Value;

/// The search result and fresh reads of the files that several photos may need to share.
pub struct VerifiedFind {
    plan: FindPlan,
    shared: HashMap<String, Option<VerifiedFile>>,
}

impl VerifiedFind {
    /// Run on the search worker. Read each shared destination once, however many copies use it.
    pub fn prepare(plan: FindPlan, candidates: &[FindCandidate]) -> Self {
        let mut claimed: HashSet<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
        let mut shared = HashMap::new();
        // commit_find checks independent matches before original-based ones. The latter never need a hash.
        for f in plan.found.iter().filter(|f| f.by != MatchBy::Original) {
            if !claimed.insert(&f.to) && (f.by == MatchBy::Content || f.verified_name_hash.is_some()) {
                shared.entry(f.to.clone()).or_insert_with(|| VerifiedFile::read(&f.to));
            }
        }
        Self { plan, shared }
    }

    /// Keep the usual command journal, persistence and single undo step. A destination newly
    /// claimed since the search cannot be shared without evidence from the worker.
    pub fn apply(self, session: &mut Session) -> Result<Value> {
        let params = self.plan.to_json();
        let result = session.run_command("library.findMissing", Some(&params), |s| {
            commit_find(s, self.plan, |path| self.shared.get(path)?.as_ref()?.current_hash(path))
        });
        session.start_waiting();
        result
    }
}

struct VerifiedFile {
    hash: String,
    #[cfg(unix)]
    version: UnixVersion,
    // Pin the file against writes, but allow a replacement by rename. Compare the live path's
    // file ID below, since the open handle can still point to the old file after a replacement.
    #[cfg(windows)]
    file: File,
}

#[cfg(unix)]
#[derive(PartialEq)]
struct UnixVersion {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(unix)]
impl From<&std::fs::Metadata> for UnixVersion {
    fn from(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self { device: m.dev(), inode: m.ino(), size: m.len(), modified: (m.mtime(), m.mtime_nsec()), changed: (m.ctime(), m.ctime_nsec()) }
    }
}

impl VerifiedFile {
    fn read(path: &str) -> Option<Self> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1 | 4); // FILE_SHARE_READ | FILE_SHARE_DELETE
        }
        let file = options.open(path).ok()?;
        let meta = file.metadata().ok().filter(|m| m.is_file())?;
        let hash = hash_reader((&file).take(meta.len()))?;
        Some(Self {
            hash,
            #[cfg(unix)]
            version: (&meta).into(),
            #[cfg(windows)]
            file,
        })
    }

    fn current_hash(&self, path: &str) -> Option<String> {
        #[cfg(unix)]
        let current = self.version == UnixVersion::from(&std::fs::metadata(path).ok()?);
        #[cfg(windows)]
        let current = {
            use winapi_util::file::information;
            let pinned = information(&self.file).ok()?;
            let at_path = information(File::open(path).ok()?).ok()?;
            pinned.file_index() != 0 && pinned.file_index() == at_path.file_index() && pinned.volume_serial_number() == at_path.volume_serial_number()
        };
        #[cfg(not(any(unix, windows)))]
        let current = {
            let _ = path;
            false
        };
        current.then(|| self.hash.clone())
    }
}
