//! Unified filesystem abstraction: read / write / erase / extended attributes.
//! Three filesystems (ext4/f2fs/erofs) implement the same traits, keeping injection format-agnostic.

use std::collections::BTreeMap;

use crate::fstoolkit::error::Result;

/// Directory entry type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Block,
    Char,
    Fifo,
    Socket,
    Unknown,
}

impl EntryKind {
    /// Derive the type from a POSIX mode.
    pub fn from_mode(mode: u16) -> Self {
        match mode & 0xF000 {
            0x8000 => Self::File,
            0x4000 => Self::Dir,
            0xA000 => Self::Symlink,
            0x6000 => Self::Block,
            0x2000 => Self::Char,
            0x1000 => Self::Fifo,
            0xC000 => Self::Socket,
            _ => Self::Unknown,
        }
    }
}

/// One filesystem entry (produced on read / consumed on write).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Name (without the path).
    pub name: String,
    /// Root-relative path such as `system/build.prop`; the root is `""`.
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    /// Full st_mode (type bits + permission bits).
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: i64,
    /// Inode number (when the format has one).
    pub inode: u64,
    /// Symlink target (Symlink only).
    pub symlink_target: Option<String>,
    /// Extended attributes (security.selinux, etc.).
    pub xattrs: BTreeMap<String, Vec<u8>>,
}

impl Entry {
    pub fn new(name: impl Into<String>, path: impl Into<String>, kind: EntryKind) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            kind,
            size: 0,
            mode: 0,
            uid: 0,
            gid: 0,
            mtime: 0,
            inode: 0,
            symlink_target: None,
            xattrs: BTreeMap::new(),
        }
    }

    /// security.selinux with the trailing NUL removed.
    pub fn selinux(&self) -> Option<&[u8]> {
        self.xattrs
            .get("security.selinux")
            .map(|v| v.strip_suffix(&[0]).unwrap_or(v))
    }
}

/// Read-only filesystem interface.
pub trait FsReader {
    /// List direct children of a directory.
    fn list(&mut self, path: &str) -> Result<Vec<Entry>>;
    /// Recursively list all entries (excluding the root).
    fn walk(&mut self) -> Result<Vec<Entry>>;
    /// Raw file bytes.
    fn read(&mut self, path: &str) -> Result<Vec<u8>>;
    /// Metadata of a single entry.
    fn stat(&mut self, path: &str) -> Result<Entry>;
    /// Read a specific extended attribute.
    fn xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>>;
    /// Filesystem type name.
    fn kind(&self) -> &'static str;
}

/// Write-side input node: path plus content source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// Byte content.
    Inline(Vec<u8>),
    /// Read from a host file (avoids keeping the whole tree in memory).
    HostFile(std::path::PathBuf),
    /// Empty (directories / symlinks).
    None,
}

/// Write-side node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub entry: Entry,
    pub content: Content,
}

impl Node {
    pub fn file(path: impl Into<String>, content: Vec<u8>) -> Self {
        let path = path.into();
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let mut e = Entry::new(name, path, EntryKind::File);
        e.size = content.len() as u64;
        e.mode = 0o100644;
        Self {
            entry: e,
            content: Content::Inline(content),
        }
    }

    pub fn dir(path: impl Into<String>) -> Self {
        let path = path.into();
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let mut e = Entry::new(name, path, EntryKind::Dir);
        e.mode = 0o040755;
        Self {
            entry: e,
            content: Content::None,
        }
    }

    pub fn symlink(path: impl Into<String>, target: impl Into<String>) -> Self {
        let path = path.into();
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let mut e = Entry::new(name, path, EntryKind::Symlink);
        e.mode = 0o120777;
        e.symlink_target = Some(target.into());
        Self {
            entry: e,
            content: Content::None,
        }
    }
}

/// Write-only filesystem interface (builds an image from a node tree).
pub trait FsWriter {
    /// Write the node tree into `out` with a target partition size of `total_size`.
    fn build(
        &mut self,
        nodes: &[Node],
        total_size: u64,
        out: &mut dyn std::io::Write,
    ) -> Result<()>;
    /// Filesystem type name.
    fn kind(&self) -> &'static str;
}

/// Erase / format interface.
pub trait FsEraser {
    /// Format an empty image and write it to `out`.
    fn format(&mut self, total_size: u64, out: &mut dyn std::io::Write) -> Result<()>;
    /// Type name.
    fn kind(&self) -> &'static str;
}
