use super::{Command, Report};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const REQUEST: &str = "inbox/command.json";
const STATE: &str = "runtime/status.json";
const MARKS: &str = "runtime/maintenance.json";
const REQUEST_LIMIT: u64 = 2048;
const REPORT_LIMIT: u64 = 128 * 1024;

#[derive(Clone)]
pub struct Mailbox(PathBuf);

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn regular(path: &Path, dir: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if (dir && meta.is_dir()) || (!dir && meta.is_file()) {
        Ok(())
    } else {
        Err(invalid())
    }
}

impl Mailbox {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        if !root.is_absolute() || root.components().any(|v| matches!(v, Component::ParentDir)) {
            return Err(invalid());
        }
        regular(&root, true)?;
        regular(&root.join("inbox"), true)?;
        regular(&root.join("runtime"), true)?;
        Ok(Self(root))
    }
    fn read<T: DeserializeOwned>(&self, name: &str, limit: u64) -> io::Result<T> {
        let path = self.0.join(name);
        regular(&path, false)?;
        let mut bytes = Vec::new();
        File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(invalid());
        }
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }
    fn write<T: Serialize>(&self, name: &str, value: &T, limit: u64) -> io::Result<()> {
        let data = serde_json::to_vec(value)?;
        if data.len() as u64 > limit {
            return Err(invalid());
        }
        let dest = self.0.join(name);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = dest.with_extension(format!("{}.{nonce}.tmp", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        let result = (|| {
            file.write_all(&data)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &dest)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
    pub fn report(&self) -> io::Result<Report> {
        self.read(STATE, REPORT_LIMIT)
    }
    pub fn publish(&self, report: &Report) -> io::Result<()> {
        self.write(STATE, report, REPORT_LIMIT)
    }
    pub fn markers(&self) -> io::Result<Vec<String>> {
        match self.read(MARKS, REQUEST_LIMIT) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            other => other,
        }
    }
    pub fn save_markers(&self, keys: &[String]) -> io::Result<()> {
        self.write(MARKS, &keys, REQUEST_LIMIT)
    }
    pub fn command(&self) -> io::Result<Option<Command>> {
        match self.read(REQUEST, REQUEST_LIMIT) {
            Ok(c) => Ok(Some(c)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn send(&self, cmd: &Command) -> io::Result<()> {
        if cmd.request <= 0 || !cmd.change.valid() {
            return Err(invalid());
        }
        self.write(REQUEST, cmd, REQUEST_LIMIT)
    }
}

#[test]
fn bounded_single_writer_exchange() {
    use super::*;
    let path = std::env::temp_dir().join(format!("of-mailbox-{}-{}", std::process::id(), now()));
    fs::create_dir(&path).unwrap();
    for name in ["inbox", "runtime"] {
        fs::create_dir(path.join(name)).unwrap();
    }
    let a = Mailbox::open(&path).unwrap();
    assert!(a.command().unwrap().is_none());
    let cmd = Command {
        request: 11,
        issued_at: 60,
        change: Change {
            id: 3,
            expected_revision: "a".repeat(64),
            edit: Edit::Maintenance { maintenance: true },
        },
    };
    a.send(&cmd).unwrap();
    let read = a.command().unwrap().unwrap();
    let mut r = Report::default();
    assert!(read.pending(&r, 65));
    assert!(!read.pending(&r, 150));
    r.receipt = Some(Receipt {
        request: 11,
        at: 70,
        outcome: Outcome::Stored,
    });
    a.publish(&r).unwrap();
    assert!(!read.pending(&a.report().unwrap(), 70));
    fs::write(path.join(STATE), vec![0u8; REPORT_LIMIT as usize + 1]).unwrap();
    assert!(a.report().is_err());
    fs::remove_dir_all(path).unwrap();
}
