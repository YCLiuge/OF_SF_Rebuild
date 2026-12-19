use super::{Objects, Source, PREFIX};
use anyhow::{ensure, Context, Result};
use md5::Md5;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

pub(super) type Dates = BTreeMap<(String, u32), Vec<String>>;
pub(super) type Files = BTreeMap<String, Arc<[u8]>>;

#[derive(Deserialize)]
struct Template {
    bundle: String,
    node: String,
    header: usize,
    info: usize,
    data: usize,
    chunks: Vec<[usize; 4]>,
}
#[derive(Deserialize)]
pub(super) struct Recipe {
    pub meta: super::calendar::Metadata,
    manifest: String,
    patch: String,
    record: usize,
    stamp: usize,
    year: i32,
    audio_records: Vec<(usize, String)>,
    slots: BTreeMap<String, BTreeMap<u32, Vec<usize>>>,
    normal: Template,
    permanent: Option<Template>,
}
fn section(raw: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    raw.get(at..at.checked_add(len).context("resource extent overflow")?)
        .context("invalid static resource extent")
}
fn insert(raw: &mut [u8], at: usize, value: &[u8]) -> Result<()> {
    raw.get_mut(
        at..at
            .checked_add(value.len())
            .context("resource extent overflow")?,
    )
    .context("invalid resource patch extent")?
    .copy_from_slice(value);
    Ok(())
}
fn object(objects: &Objects, hash: &str) -> Result<Arc<[u8]>> {
    ensure!(super::digest(hash, 64), "invalid resource object digest");
    let Source::Shared(bytes) = objects.load(hash)? else {
        anyhow::bail!("invalid resource source")
    };
    Ok(bytes)
}
impl Recipe {
    fn version(&self, hash: &[u8]) -> Result<String> {
        let t = crate::economy::calendar::parse(&format!("{}-01-01", self.year))
            .context("invalid package namespace")?;
        let text = crate::economy::calendar::format(
            t + i64::from(u32::from_be_bytes(hash[..4].try_into()?)),
        );
        Ok(text.replace([' ', ':'], "-"))
    }
    pub fn publish(
        &self,
        objects: &Objects,
        dates: &Dates,
        permanent: bool,
        stage: u32,
    ) -> Result<(String, Files)> {
        let template = if permanent {
            self.permanent.as_ref().unwrap_or(&self.normal)
        } else {
            &self.normal
        };
        let original = object(objects, &template.node)?;
        let mut node = original.to_vec();
        super::stage::apply(&mut node, stage)?;
        for ((name, id), times) in dates {
            let Some(positions) = self.slots.get(name).and_then(|sheet| sheet.get(id)) else {
                continue;
            };
            ensure!(
                times.len() == positions.len(),
                "invalid number of dates for {name} {id}"
            );
            for (pos, t) in positions.iter().zip(times) {
                ensure!(t.len() == 19 && t.is_ascii());
                insert(&mut node, *pos, t.as_bytes())?;
            }
        }
        let fixed = object(objects, &template.bundle)?;
        let mut bundle = section(&fixed, 0, template.data)?.to_vec();
        for (i, &[at, count, packed, stored]) in template.chunks.iter().enumerate() {
            let block = section(&node, at, count)?;
            if block == section(&original, at, count)? {
                bundle.extend_from_slice(section(&fixed, packed, stored)?);
            } else {
                let slot = template.info + 20 + 10 * i;
                insert(&mut bundle, slot + 4, &u32::try_from(count)?.to_be_bytes())?;
                insert(&mut bundle, slot + 8, &[0, 0])?;
                bundle.extend_from_slice(block);
            }
        }
        let length = u64::try_from(bundle.len())?;
        insert(&mut bundle, template.header, &length.to_be_bytes())?;
        let bundle_id = hex::encode(Md5::digest(&bundle));
        let manifest = object(objects, &self.manifest)?;
        ensure!(
            section(&manifest, self.stamp, 19)? == self.patch.as_bytes(),
            "invalid stock version marker"
        );
        let mut hash = Sha256::new();
        hash.update(&bundle);
        hash.update(&*manifest);
        let initial = self.version(&hash.finalize())?;
        let mut bytes = manifest.to_vec();
        insert(&mut bytes, self.stamp, initial.as_bytes())?;
        insert(
            &mut bytes,
            self.record,
            &crc32fast::hash(&node).to_le_bytes(),
        )?;
        insert(&mut bytes, self.record + 6, bundle_id.as_bytes())?;
        insert(
            &mut bytes,
            self.record + 40,
            hex::encode(crc32fast::hash(&bundle).to_le_bytes()).as_bytes(),
        )?;
        insert(&mut bytes, self.record + 48, &length.to_le_bytes())?;
        let version = if self.audio_records.is_empty() {
            initial
        } else {
            for (at, replacement) in &self.audio_records {
                let data = hex::decode(replacement)?;
                ensure!(data.len() == 56);
                insert(&mut bytes, *at, &data)?;
            }
            let stamp = self.version(&Sha256::digest(&bytes))?;
            insert(&mut bytes, self.stamp, stamp.as_bytes())?;
            stamp
        };
        let name = format!("{PREFIX}_{version}");
        let checksum = hex::encode(Md5::digest(&bytes)).into_bytes();
        Ok((
            version,
            Files::from([
                (format!("{name}.bytes"), bytes.into()),
                (format!("{name}.hash"), checksum.into()),
                (format!("{bundle_id}.bundle"), bundle.into()),
            ]),
        ))
    }
}
