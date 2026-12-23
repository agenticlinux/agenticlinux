//! One error type for the whole crate. The kind decides the exit status.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Anything else.
    Other,
    /// Bad command line.
    Usage,
    /// `undo` found paths that changed again after the revision.
    Conflict,
    /// Not enough free space; nothing was recorded.
    NoSpace,
    /// The caller may not do this.
    Denied,
    /// The store or its history is damaged or has an unknown format.
    Corrupt,
    /// The revision, path or root does not exist.
    NotFound,
    /// Another writer holds the store.
    Busy,
}

#[derive(Debug)]
pub struct Error {
    pub kind: Kind,
    pub msg: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: Kind, msg: impl Into<String>) -> Error {
        Error { kind, msg: msg.into() }
    }
    pub fn other(msg: impl Into<String>) -> Error {
        Error::new(Kind::Other, msg)
    }
    pub fn usage(msg: impl Into<String>) -> Error {
        Error::new(Kind::Usage, msg)
    }
    pub fn corrupt(msg: impl Into<String>) -> Error {
        Error::new(Kind::Corrupt, msg)
    }
    pub fn denied(msg: impl Into<String>) -> Error {
        Error::new(Kind::Denied, msg)
    }
    pub fn not_found(msg: impl Into<String>) -> Error {
        Error::new(Kind::NotFound, msg)
    }

    /// Exit status of the command line tool.
    pub fn exit_code(&self) -> i32 {
        match self.kind {
            Kind::Other => 1,
            Kind::Usage => 2,
            Kind::Conflict => 3,
            Kind::NoSpace => 4,
            Kind::Denied => 5,
            Kind::Corrupt => 6,
            Kind::NotFound => 7,
            Kind::Busy => 8,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        let kind = match e.raw_os_error() {
            Some(libc::ENOSPC) | Some(libc::EDQUOT) => Kind::NoSpace,
            Some(libc::EACCES) | Some(libc::EPERM) => Kind::Denied,
            Some(libc::ENOENT) => Kind::NotFound,
            _ => Kind::Other,
        };
        Error::new(kind, e.to_string())
    }
}

/// Add context to an I/O error: `ctx(open(path))`.
pub trait Context<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T>;
}

impl<T> Context<T> for std::io::Result<T> {
    fn ctx(self, what: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|e| {
            let mut err = Error::from(e);
            err.msg = format!("{}: {}", what(), err.msg);
            err
        })
    }
}
