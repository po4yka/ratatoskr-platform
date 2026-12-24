//! The blob root of Edge: files by content address, readable for the group of the root.

use std::io;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt as _};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::Semaphore;

/// How many files are copied at a time. Each one is at most 50 MiB on the one disk of the host.
const MAX_COPIES: usize = 4;

/// How far into the file the mark of a PDF may stand. Readers accept some bytes before it.
const HEADER_WINDOW: usize = 1024;

const PDF_MARK: &[u8] = b"%PDF-";

/// The blob root that Edge owns: `<root>/sha256/<first 2 digits>/<other 62 digits>`.
#[derive(Debug)]
pub struct FileStore {
    root: PathBuf,
    copies: Semaphore,
}

/// A complete copy that has no public name yet. It is removed when it is dropped.
#[derive(Debug)]
pub(crate) struct Part {
    path: PathBuf,
    pub(crate) sha256: String,
    pub(crate) byte_size: u64,
    pub(crate) is_pdf: bool,
}

/// A file under its temporary name, which goes with it.
struct Unfinished(PathBuf);

impl Drop for Unfinished {
    fn drop(&mut self) {
        // An empty path is a file that a `Part` took over.
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // It is gone already when the part was published.
        let _ = std::fs::remove_file(&self.path);
    }
}

impl FileStore {
    /// The store under `root`, which the operator creates with its group.
    #[must_use]
    pub const fn new(root: PathBuf) -> Self {
        Self {
            root,
            copies: Semaphore::const_new(MAX_COPIES),
        }
    }

    pub(super) fn temporary_files(&self) -> PathBuf {
        self.root.join("staging")
    }

    pub(super) fn published_files(&self) -> PathBuf {
        self.root.join("sha256")
    }

    /// Where the file with this digest lies. `None` for a text that is no digest.
    pub(super) fn path(&self, sha256: &str) -> Option<PathBuf> {
        let is_digest = sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
        let (prefix, rest) = sha256.split_at_checked(2).filter(|_| is_digest)?;
        Some(self.published_files().join(prefix).join(rest))
    }

    /// Copy `frames` into a private file and hash the bytes on their way.
    pub(crate) async fn copy<S>(&self, frames: S) -> io::Result<Part>
    where
        S: Stream<Item = io::Result<Bytes>>,
    {
        let _permit = self.copies.acquire().await.map_err(io::Error::other)?;
        let directory = self.temporary_files();
        make_directory(&directory)?;
        let mut unfinished =
            Unfinished(directory.join(format!("{}.part", uuid::Uuid::now_v7().simple())));
        let mut file = tokio::fs::File::from_std(
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&unfinished.0)?,
        );
        let mut hasher = Sha256::new();
        let mut byte_size = 0_u64;
        let mut head: Vec<u8> = Vec::with_capacity(HEADER_WINDOW);
        let mut frames = std::pin::pin!(frames);
        while let Some(frame) = frames.next().await {
            let frame = frame?;
            let wanted = HEADER_WINDOW.saturating_sub(head.len());
            head.extend(frame.iter().take(wanted));
            hasher.update(&frame);
            byte_size = byte_size.saturating_add(u64::try_from(frame.len()).unwrap_or(u64::MAX));
            file.write_all(&frame).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        Ok(Part {
            path: std::mem::take(&mut unfinished.0),
            sha256: crate::uploads::hex_encode(&hasher.finalize()),
            byte_size,
            is_pdf: head.windows(PDF_MARK.len()).any(|bytes| bytes == PDF_MARK),
        })
    }

    /// Give a part its public name. The same bytes under that name are replaced by themselves.
    pub(crate) async fn publish(&self, part: &Part) -> io::Result<()> {
        let target = self
            .path(&part.sha256)
            .ok_or_else(|| io::Error::other("the digest is not one"))?;
        let (root, source) = (self.root.clone(), part.path.clone());
        tokio::task::spawn_blocking(move || publish(&root, &source, &target))
            .await
            .map_err(io::Error::other)?
    }
}

fn publish(root: &Path, source: &Path, target: &Path) -> io::Result<()> {
    let group = std::fs::metadata(root)?.gid();
    let prefix = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let all = prefix.parent().ok_or(io::ErrorKind::InvalidInput)?;
    for directory in [all, prefix] {
        make_directory(directory)?;
        share(directory, group, 0o750)?;
    }
    share(source, group, 0o640)?;
    std::fs::rename(source, target)?;
    std::fs::File::open(prefix)?.sync_all()
}

fn make_directory(path: &Path) -> io::Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Let `group` read `path`.
///
/// The umask of the unit hides every new file from the group, and `RestrictSUIDSGID=` forbids Edge to
/// set a setgid bit. So the group and the mode are set here, and neither needs that bit.
fn share(path: &Path, group: u32, mode: u32) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.gid() != group {
        std::os::unix::fs::chown(path, None, Some(group))?;
    }
    if metadata.permissions().mode() & 0o777 != mode {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
