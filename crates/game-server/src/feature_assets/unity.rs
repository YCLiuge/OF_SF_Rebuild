//! Validate the desktop UnityFS sprite container before publishing replacement artwork.
use anyhow::{bail, ensure, Context, Result};
use std::collections::BTreeSet;

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).context("offset")?;
        let out = self
            .data
            .get(self.pos..end)
            .context("truncated container")?;
        self.pos = end;
        Ok(out)
    }
    fn n<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into()?)
    }
    fn u32(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.n()?) as usize)
    }
    fn le(&mut self) -> Result<usize> {
        Ok(u32::from_le_bytes(self.n()?) as usize)
    }
    fn u64(&mut self) -> Result<usize> {
        Ok(u64::from_be_bytes(self.n()?).try_into()?)
    }
    fn text(&mut self) -> Result<&'a str> {
        let end = self.data[self.pos..]
            .iter()
            .position(|&c| c == 0)
            .context("unterminated string")?;
        let s = self.take(end)?;
        self.take(1)?;
        Ok(std::str::from_utf8(s)?)
    }
    fn align(&mut self, n: usize) -> Result<()> {
        self.take((n - self.pos % n) % n)?;
        Ok(())
    }
}
fn chunk(data: &[u8], n: usize, mode: u16) -> Result<Vec<u8>> {
    match mode & 63 {
        0 if data.len() == n => Ok(data.to_vec()),
        2 | 3 => {
            let bytes = lz4_flex::block::decompress(data, n)?;
            ensure!(bytes.len() == n, "incomplete UnityFS block");
            Ok(bytes)
        }
        _ => bail!("unsupported Unity compression"),
    }
}
fn texture_file(data: &[u8]) -> Result<()> {
    let mut r = Reader { data, pos: 8 };
    ensure!(r.u32()? == 22, "unsupported serialized file");
    r.take(4)?;
    ensure!(r.take(4)? == [0, 0, 0, 0], "expected little endian data");
    let meta = r.u32()?;
    ensure!(r.u64()? == data.len(), "serialized size differs");
    let start = r.u64()?;
    r.take(8)?;
    ensure!(
        r.pos + meta <= start && start <= data.len(),
        "serialized data offset"
    );
    r.data = &data[..r.pos + meta];
    ensure!(
        r.text()?.starts_with("2021.3.") && r.le()? == 19 && r.take(1)? == [1],
        "expected PC sprite metadata"
    );
    let types = r.le()?;
    ensure!((1..=3).contains(&types), "artwork types");
    let mut classes = BTreeSet::new();
    for _ in 0..types {
        let class = r.le()?;
        ensure!(
            matches!(class, 28 | 142 | 213) && classes.insert(class),
            "only Texture2D, AssetBundle and Sprite are accepted"
        );
        ensure!(r.take(3)? == [0, 255, 255], "unexpected script type");
        r.take(16)?;
        let nodes = r.le()?;
        let names = r.le()?;
        r.take(nodes.checked_mul(32).context("type tree")?)?;
        r.take(names)?;
        let deps = r.le()?;
        r.take(deps.checked_mul(4).context("type dependencies")?)?;
    }
    ensure!(
        classes.contains(&28) && classes.contains(&142),
        "missing texture or AssetBundle"
    );
    let objects = r.le()?;
    ensure!((1..=8192).contains(&objects), "artwork object count");
    for _ in 0..objects {
        r.align(4)?;
        r.take(8)?;
        let offset = usize::try_from(u64::from_le_bytes(r.n()?))?;
        let len = r.le()?;
        ensure!(
            offset
                .checked_add(len)
                .is_some_and(|end| end <= data.len() - start)
                && r.le()? < types,
            "invalid artwork object"
        );
    }
    ensure!(
        r.le()? == 0
            && r.le()? == 0
            && r.le()? == 0
            && r.text()?.is_empty()
            && r.pos == r.data.len(),
        "unexpected external or script references"
    );
    Ok(())
}
pub(super) fn crc(data: &[u8]) -> Result<u32> {
    let mut r = Reader { data, pos: 0 };
    ensure!(
        r.text()? == "UnityFS" && r.u32()? == 8,
        "expected UnityFS 8"
    );
    r.text()?;
    r.text()?;
    ensure!(r.u64()? == data.len(), "bundle size differs");
    let packed = r.u32()?;
    let plain = r.u32()?;
    let flags = r.u32()?;
    ensure!(
        plain <= 1 << 20 && packed <= 1 << 20,
        "UnityFS header too large"
    );
    r.align(16)?;
    let info = if flags & 128 != 0 {
        let end = data.len().checked_sub(packed).context("table offset")?;
        r.data = &data[..end];
        &data[end..]
    } else {
        r.take(packed)?
    };
    if flags & 512 != 0 {
        r.align(16)?;
    }
    let info = chunk(info, plain, flags as u16)?;
    let mut table = Reader {
        data: &info,
        pos: 16,
    };
    let count = table.u32()?;
    ensure!((1..=4096).contains(&count), "UnityFS blocks");
    let mut out = Vec::new();
    for _ in 0..count {
        let size = table.u32()?;
        let n = table.u32()?;
        let mode = u16::from_be_bytes(table.n()?);
        ensure!(
            size <= 64 << 20 && out.len() + size <= 64 << 20,
            "artwork expands beyond permitted size"
        );
        out.extend(chunk(r.take(n)?, size, mode)?);
    }
    ensure!(r.pos == r.data.len(), "unexpected trailing block");
    let files = table.u32()?;
    ensure!(
        (1..=2).contains(&files),
        "unexpected files in sprite bundle"
    );
    let mut base = String::new();
    let mut expected_start = 0;
    for i in 0..files {
        let off = table.u64()?;
        let len = table.u64()?;
        table.u32()?;
        let name = table.text()?;
        ensure!(off == expected_start, "unexpected node layout");
        expected_start = off.checked_add(len).context("node size")?;
        let slice = out.get(off..expected_start).context("truncated node")?;
        if i == 0 {
            ensure!(
                name.strip_prefix("CAB-")
                    .is_some_and(|s| s.len() == 32 && s.bytes().all(|v| v.is_ascii_hexdigit())),
                "expected serialized artwork"
            );
            base = name.to_owned();
            texture_file(slice)?;
        } else {
            ensure!(name == format!("{base}.resS"), "unexpected embedded file");
        }
    }
    ensure!(
        table.pos == info.len() && expected_start == out.len(),
        "unexpected UnityFS data"
    );
    Ok(crc32fast::hash(&out))
}
