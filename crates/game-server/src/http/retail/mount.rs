use anyhow::{anyhow,bail,ensure,Context,Result};
use md5::Md5;
use sha2::{Digest,Sha256};
use std::{collections::BTreeMap,fs::{self,File},io::{Read,Seek,SeekFrom},path::{Path,PathBuf}};

pub(super) const BASE:&str="2026-10-21-14-05-50";
pub(super) const PATCH:&str="2026-11-07-22-39-35";
pub(super) const PREFIX:&str="PackageManifest_DefaultPackage";
const BILI:&str="2026-10-21-14-06-13";
const STEAM:&str="2026-10-24-12-00-58";
/// Build, packaged fingerprint, patch, active fingerprint, active bundle count.
const TAP:&str="cb7dd3bb6e9ed0702ceb3c1ca96f43998d4af904327ba4c349224947d976f8be";
const GLOBAL:&str="7292d79c83697dcacfe562e9f81fa91eb8c8e679ed74c6fd2b95f19e75a25b78";
const SERIES:&[(&str,&str,&str,&str,usize)]=&[
    (BASE,TAP,PATCH,"8c467ba267e06ffa4cd6e3dcb2326a6afc403c7f5e1c2dc18bcc1e83410204d9",8936),
    (BASE,TAP,"2026-11-25-10-44-03","7c1d25a4b2efcc802a45e841cf95ae8438f317d68dd1e37ce2c6eee8ab707de6",8936),
    (BASE,TAP,"2026-11-25-19-54-41","c5c6219f13c7cbac864e4cb04929979997fbe22e0d137ce5023edc89f52668c5",8936),
    (BILI,"c2e09ac78f589ca1c84260c25d36cc5eb3534a9a7e1c2b155e5d195f5608c326","2026-11-25-19-54-31","254efb92ca46620ff3ea3d000ea1494c772acaccdaad4f5b48ca0e674c7b464c",8936),
    (STEAM,GLOBAL,STEAM,GLOBAL,9809),
    (STEAM,GLOBAL,"2026-11-25-17-28-12","471fa0c2e6da3b620f2d509b901a375300f4fbd546d7c1e88a5031ac3951c452",9814),
];

pub(super) struct Mount{
    pub build:String,
    pub patch:String,
    root:PathBuf,
    stock:BTreeMap<String,(u64,Vec<PathBuf>)>,
    metadata:BTreeMap<String,std::sync::Arc<[u8]>>,
}
fn hex_(s:&[u8])->bool{s.iter().all(|v|v.is_ascii_digit()||(b'a'..=b'f').contains(v))}

fn records(manifest:&[u8])->Result<BTreeMap<String,u64>>{
    let mut items=BTreeMap::new();
    for (i,_) in manifest.windows(7).enumerate().filter(|(_,s)|*s==b".bundle"){
        let Some(token)=manifest.get(i+11..i+63)else{continue};
        if token.get(..2)!=Some(&[32,0])|| !hex_(&token[2..34])||token[34..36]!=[8,0]|| !hex_(&token[36..44]){continue}
        let hash=std::str::from_utf8(&token[2..34])?;
        let length=u64::from_le_bytes(token[44..52].try_into()?);
        ensure!(items.insert(hash.to_owned(),length).is_none(),"duplicate bundle");
    }
    Ok(items)
}

fn small_file(root:&Path,path:&Path,max:u64)->Result<Vec<u8>>{
    let p=path.canonicalize()?;
    ensure!(p.starts_with(root),"resource escapes configured root");
    let f=File::open(p)?;ensure!(f.metadata()?.len()<=max,"resource metadata exceeds limit");
    let mut b=Vec::new();f.take(max+1).read_to_end(&mut b)?;ensure!(b.len() as u64<=max);Ok(b)
}
impl Mount{
    pub(super) fn new(root:&Path)->Result<Self>{
        let root=root.canonicalize()?;
        let build=String::from_utf8(small_file(&root,&root.join("version"),128)?)?.trim().to_owned();
        let packaged=root.join("launcher_Data/StreamingAssets/yoo/DefaultPackage");
        let cached=root.join("launcher_Data/yoo/DefaultPackage");
        let manifests=cached.join("ManifestFiles");let stock=root.join(".of-plaza-stock");
        let version=format!("{PREFIX}.version");let mut active_dir=manifests.clone();
        if !active_dir.join(&version).is_file()&&build==STEAM{active_dir=packaged.clone();}
        let installed=String::from_utf8(small_file(&root,&active_dir.join(&version),128)?)?.trim().to_owned();
        let private_copy=root.join(".of-private-client.json").is_file();
        let patch=if SERIES.iter().any(|r|r.0==build&&r.2==installed){installed}else{
            let stamp=installed.as_bytes();
            ensure!(private_copy&&stamp.len()==19&&stamp.iter().enumerate().all(|(i,&b)|if [4,7,10,13,16].contains(&i){b==b'-'}else{b.is_ascii_digit()}),"unrecognized installed client version");
            let year:u32=installed[..4].parse()?;
            ensure!((2000..5000).contains(&year)||[4600,4800,5000,6000,6200].iter().any(|start|(*start..=*start+136).contains(&year)),"unrecognized issued calendar");
            let issued=format!("{PREFIX}_{installed}");
            let receipt=small_file(&root,&stock.join(format!("{issued}.sha256")),128)?;
            let blob=small_file(&root,&active_dir.join(format!("{issued}.bytes")),64<<20)?;
            let md=small_file(&root,&active_dir.join(format!("{issued}.hash")),128)?;
            ensure!(std::str::from_utf8(&receipt)?.trim()==hex::encode(Sha256::digest(&blob))&&std::str::from_utf8(&md)?.trim()==hex::encode(Md5::digest(&blob)),"issued calendar checksum mismatch");
            let origin=stock.join(format!("{issued}.base"));
            if !origin.exists()&&build==BASE{PATCH.to_owned()}else{String::from_utf8(small_file(&root,&origin,128)?)?.trim().to_owned()}
        };
        let &(_,base_digest,_,patch_digest,size)=SERIES.iter().find(|r|r.0==build&&r.2==patch).context("unrecognized installed client manifest")?;
        let mut metadata=BTreeMap::from([(version,std::sync::Arc::<[u8]>::from(patch.as_bytes()))]);
        let mut data=BTreeMap::new();
        for (edition,first,digest,active) in [(&build,&packaged,base_digest,false),(&patch,&active_dir,patch_digest,true)]{
            let bytes=format!("{PREFIX}_{edition}.bytes");let hash=format!("{PREFIX}_{edition}.hash");
            let dir=if first.join(&bytes).is_file()||!private_copy||!active{first}else{&stock};
            let blob=small_file(&root,&dir.join(&bytes),64<<20)?;
            ensure!(hex::encode(Sha256::digest(&blob))==digest,"manifest digest differs from the original client");
            let stamp=small_file(&root,&dir.join(&hash),128)?;
            ensure!(std::str::from_utf8(&stamp)?.trim()==hex::encode(Md5::digest(&blob)),"manifest checksum differs from original content");
            if active{data=records(&blob)?;ensure!(data.len()==size,"incomplete resource manifest");}
            metadata.insert(bytes,blob.into());metadata.insert(hash,stamp.into());
        }
        let mut files=BTreeMap::new();
        for (hash,n) in data{
            let leaf=format!("{hash}.bundle");
            let mut paths=vec![cached.join("CacheFiles").join(&hash[..2]).join(&hash).join("__data"),packaged.join(&leaf)];
            if private_copy{paths.push(stock.join(&leaf));}
            ensure!(paths.iter().any(|p|fs::metadata(p).is_ok_and(|m|m.is_file()&&m.len()==n)),"missing installed bundle {hash}");
            files.insert(leaf,(n,paths));
        }
        Ok(Self{build,patch,root,stock:files,metadata})
    }
    pub(super) fn has_bundle(&self,key:&str)->bool{self.stock.contains_key(key)}
    pub(super) fn file(&self,key:&str)->Result<Option<Source>>{
        if let Some(data)=self.metadata.get(key){return Ok(Some(Source::Shared(data.clone())))}
        let Some((n,choices))=self.stock.get(key)else{return Ok(None)};
        let digest=key.strip_suffix(".bundle").ok_or_else(||anyhow!("invalid bundle name"))?;
        for choice in choices{
            let Ok(p)=choice.canonicalize()else{continue};if !p.starts_with(&self.root){continue}
            let Ok(mut f)=File::open(p)else{continue};let meta=f.metadata()?;if !meta.is_file()||meta.len()!=*n{continue}
            let mut hasher=Md5::new();let mut buf=[0;64*1024];loop{let n=f.read(&mut buf)?;if n==0{break}hasher.update(&buf[..n]);}
            if hex::encode(hasher.finalize())==digest{f.seek(SeekFrom::Start(0))?;return Ok(Some(Source::File(f,*n)))}
        }
        bail!("original resource unavailable or changed")
    }
}
pub(super) enum Source{Memory(Vec<u8>),Shared(std::sync::Arc<[u8]>),File(File,u64)}
impl Source{pub(super) fn len(&self)->u64{match self{Self::Memory(v)=>v.len() as u64,Self::Shared(v)=>v.len() as u64,Self::File(_,n)=>*n}}}
