//! Local delivery control contract. Only the realm writes policy/ and only the
//! content service writes runtime/. Both files have a single writer per host.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_REVISION: u64 = (1 << 53) - 1;
pub const STALE_SECONDS: u64 = 15;
pub const POLICY: &str = "policy/limits.json";
pub const STATUS: &str = "runtime/status.json";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub revision: u64,
    pub bytes_per_second: u64,
    pub parallel: usize,
}
impl Limits {
    pub fn valid(self) -> bool {
        (1..=MAX_REVISION).contains(&self.revision)
            && (256 * 1024..=1024 * 1024 * 1024).contains(&self.bytes_per_second)
            && (1..=12).contains(&self.parallel)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub applied: Limits,
    pub active: usize,
    pub throughput: u64,
    pub sampled_at: u64,
    pub read_error: bool,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
pub struct Control(PathBuf);

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn check(path: &Path, directory: bool) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if (directory && !m.is_dir()) || (!directory && !m.is_file()) {
        return Err(invalid());
    }
    Ok(())
}

impl Control {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let root = path.into();
        if !root.is_absolute() || root.components().any(|v| matches!(v, Component::ParentDir)) {
            return Err(invalid());
        }
        check(&root, true)?;
        for name in ["policy", "runtime"] {
            check(&root.join(name), true)?;
        }
        Ok(Self(root))
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> io::Result<T> {
        let path = self.0.join(name);
        check(&path, false)?;
        let mut buf = Vec::new();
        File::open(path)?.take(4097).read_to_end(&mut buf)?;
        if buf.len() > 4096 {
            return Err(invalid());
        }
        Ok(serde_json::from_slice(&buf)?)
    }

    fn write<T: Serialize>(&self, name: &str, value: &T, durable: bool) -> io::Result<()> {
        let path = self.0.join(name);
        let temp = path.with_extension(format!(
            "{}.{}.tmp",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut file = File::create_new(&temp)?;
        let res = (|| {
            file.write_all(&serde_json::to_vec(value)?)?;
            if durable {
                file.sync_all()?;
            }
            drop(file);
            fs::rename(&temp, &path)
        })();
        if res.is_err() {
            let _ = fs::remove_file(temp);
        }
        res
    }

    pub fn limits(&self) -> io::Result<Limits> {
        let v: Limits = self.read(POLICY)?;
        if !v.valid() {
            return Err(invalid());
        }
        Ok(v)
    }

    pub fn status(&self) -> io::Result<Status> {
        self.read(STATUS)
    }

    pub fn save(&self, limits: Limits) -> io::Result<()> {
        if !limits.valid() {
            return Err(invalid());
        }
        self.write(POLICY, &limits, true)
    }

    pub fn report(&self, status: Status) -> io::Result<()> {
        self.write(STATUS, &status, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_replacement_and_independent_readback() {
        let base = std::env::temp_dir().join(format!("of-limits-{}-{}", std::process::id(), now()));
        fs::create_dir(&base).unwrap();
        fs::create_dir(base.join("policy")).unwrap();
        fs::create_dir(base.join("runtime")).unwrap();
        let control = Control::open(&base).unwrap();
        let original = Limits {
            revision: 1,
            bytes_per_second: 4194304,
            parallel: 8,
        };
        control.save(original).unwrap();
        control
            .report(Status {
                applied: original,
                active: 1,
                throughput: 100,
                sampled_at: now(),
                read_error: false,
            })
            .unwrap();
        for bad in [
            Limits {
                parallel: 13,
                ..original
            },
            Limits {
                revision: 0,
                ..original
            },
            Limits {
                bytes_per_second: 0,
                ..original
            },
        ] {
            assert!(control.save(bad).is_err());
        }
        assert_eq!(control.limits().unwrap(), original);
        let next = Limits {
            revision: 2,
            bytes_per_second: 67108864,
            ..original
        };
        control.save(next).unwrap();
        assert_eq!(Control::open(&base).unwrap().limits().unwrap(), next);
        assert_eq!(control.status().unwrap().applied, original);
        fs::write(base.join(POLICY), b"{").unwrap();
        assert!(control.limits().is_err());
        fs::remove_dir_all(base).unwrap();
    }
}
