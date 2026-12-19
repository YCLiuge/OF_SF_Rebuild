//! Offline issuance of an additional launcher credential for an existing played character.
use crate::accounts;
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use sqlx::{Connection, PgConnection};
use std::{
    env,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) const UPGRADE: &str = "ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS profile_played boolean, ADD COLUMN IF NOT EXISTS legacy_identity_name_key text";
const USAGE: &str = "issue-profile [--slot SLOT | --nickname NAME] --out NEW_FILE";

struct StagedFile(PathBuf);
impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn private_file(path: &Path) -> Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?)
}

#[cfg(windows)]
fn private_file(path: &Path) -> Result<fs::File> {
    use std::{
        io,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{LocalFree, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL},
    };
    // Use an absolute system path. Obtain the SID independently of the display language.
    let executable = PathBuf::from(env::var_os("SystemRoot").context("SystemRoot is required")?)
        .join("System32/whoami.exe");
    let output = std::process::Command::new(executable)
        .args(["/user", "/fo", "csv", "/nh"])
        .output()?;
    ensure!(output.status.success(), "could not identify the operator");
    let record = String::from_utf8_lossy(&output.stdout);
    let sid = record
        .trim()
        .rsplit(',')
        .next()
        .unwrap_or("")
        .trim_matches('"');
    ensure!(
        sid.starts_with("S-1-")
            && sid[4..]
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        "invalid operator SID"
    );
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})")
        .encode_utf16()
        .chain([0])
        .collect();
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    ensure!(
        !path[..path.len() - 1].contains(&0),
        "invalid output filename"
    );
    let mut descriptor = ptr::null_mut();
    // The security descriptor is valid until LocalFree. CreateFileW copies it and gives us
    // ownership of the newly created handle. No inherited permission window exists.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(fs::File::from_raw_handle(handle))
        };
        LocalFree(descriptor);
        Ok(result?)
    }
}

// Publish before committing so a committed profile always has a durable copy of its secret.
fn publish(target: &Path, document: &serde_json::Value) -> Result<()> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = target
        .file_name()
        .context("expected a new profile filename")?;
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    let temporary = parent.join(format!(".of-issue-{:032x}.tmp", rand::random::<u128>()));
    let mut handle = private_file(&temporary)?;
    let staged = StagedFile(temporary);
    serde_json::to_writer(&mut handle, document)?;
    handle.write_all(b"\n")?;
    handle.sync_all()?;
    drop(handle);
    fs::hard_link(&staged.0, parent.join(file_name)).context("could not publish credential; choose an unused filename on a filesystem supporting hard links")?;
    #[cfg(unix)]
    fs::File::open(&parent)?.sync_all()?;
    Ok(())
}

pub(crate) async fn create(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    const USAGE: &str =
        "create-player [--nickname NAME | --ask-name] [--out NEW_FILE] [--resources DIR]";
    let mut nickname = None;
    let mut ask = false;
    let mut output = None;
    let mut resources = env::var_os("OFSF_RESOURCES")
        .map(PathBuf::from)
        .unwrap_or_else(|| "resources".into());
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help") => {
                println!("{USAGE}");
                return Ok(());
            }
            Some("--ask-name") if nickname.is_none() => ask = true,
            Some("--nickname") if !ask && nickname.is_none() => {
                nickname = Some(
                    args.next()
                        .and_then(|v| v.into_string().ok())
                        .context(USAGE)?,
                )
            }
            Some("--out") if output.is_none() => {
                output = Some(PathBuf::from(args.next().context(USAGE)?))
            }
            Some("--resources") => resources = PathBuf::from(args.next().context(USAGE)?),
            _ => bail!(USAGE),
        }
    }
    if ask {
        print!("Nickname (Enter for automatic): ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !line.trim().is_empty() {
            nickname = Some(line.trim().into())
        }
    }
    let dsn = env::var("OFSF_DATABASE_URL").context("set OFSF_DATABASE_URL")?;
    let options:sqlx::postgres::PgConnectOptions=dsn.parse()?;
    let mut owner=PgConnection::connect_with(&options.clone().application_name("ofsf-create-control")).await?;
    let exclusive=crate::realm_lease::exclusive(&mut owner).await?;
    let mut tx = owner.begin().await?;
    if !exclusive {crate::realm_lease::online(&mut tx).await?;}
    let generation=crate::realm_lease::Generation::start(&mut tx,exclusive).await?;
    let pool=generation.pool(3,std::time::Duration::from_secs(10))
        .connect_with(options.application_name("ofsf-create-bootstrap")).await?;
    crate::import::ensure_ready(&pool).await?;
    let initialized: bool =
        sqlx::query_scalar("SELECT to_regclass('public.of_native_players') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
    if initialized {
        crate::scene::actions::load_role_catalog(&resources)?;
        crate::management::rules::startup(&pool).await?;
        let starter =
            serde_json::from_slice(include_bytes!("../../content/starter-inventory.json"))?;
        crate::economy::prepare_starter(&pool, &starter).await?;
    } else {
        ensure!(exclusive, "cannot initialize an active realm");
        crate::runtime::Runtime::open(pool.clone(), &resources).await?;
    }
    let doc = accounts::create_profile(&mut tx, nickname.as_deref())
        .await
        .map_err(|e| anyhow::anyhow!(e.1))?;
    let target = output.unwrap_or_else(|| {
        Path::new("profiles").join(format!(
            "{}.json",
            doc["slot"].as_str().expect("generated slot")
        ))
    });
    publish(&target, &doc)?;
    tx.commit()
        .await
        .context("credential was written; verify its login before reissuing")?;
    println!(
        "Private player created. Credentials file: {}",
        target.display()
    );
    Ok(())
}

pub(super) async fn command(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let (mut slot, mut nickname, mut output) = (None, None, None);
    while let Some(flag) = args.next() {
        let flag = flag.to_str().context(USAGE)?;
        if flag == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        let value = args.next().context(USAGE)?;
        match flag {
            "--slot" if slot.is_none() && nickname.is_none() => {
                slot = Some(value.into_string().ok().context(USAGE)?)
            }
            "--nickname" if slot.is_none() && nickname.is_none() => {
                let name = value.into_string().ok().context(USAGE)?;
                nickname = Some(accounts::folded_name(&name));
            }
            "--out" if output.is_none() => output = Some(PathBuf::from(value)),
            _ => bail!(USAGE),
        }
    }
    let target = output.context(USAGE)?;
    let dsn = env::var("OFSF_DATABASE_URL").context("set OFSF_DATABASE_URL")?;
    let mut db = PgConnection::connect(&dsn).await?;
    let mut tx = db.begin().await?;
    let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(6177445104)")
        .fetch_one(&mut *tx)
        .await?;
    ensure!(held, "stop the realm before issuing a profile");
    sqlx::query(UPGRADE).execute(&mut *tx).await?;
    let candidates: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT p.uid,p.slot,p.name FROM of_native_players p
         WHERE (p.profile_played IS TRUE OR (p.last_join>0 AND (p.source_local_uid IS NULL OR p.last_join<>p.registered_at)))
         AND CASE WHEN $1::text IS NOT NULL THEN p.slot=$1
                  WHEN $2::text IS NOT NULL THEN p.name_key=$2 OR p.legacy_identity_name_key=$2
                  ELSE EXISTS(SELECT FROM of_native_sdk_bindings b WHERE b.uid=p.uid) END LIMIT 2")
        .bind(slot).bind(nickname).fetch_all(&mut *tx).await?;
    let [(uid, slot, display)] = candidates.as_slice() else {
        bail!("choose one already-played character with --nickname or --slot; an older import can restore its original selection data by replaying the same cold backup");
    };
    let key = accounts::token("ofk_");
    let digest = accounts::digest(&key);
    // Slot 1 in the hash array authorizes SDK management. For native password-only roles
    // generate an unreachable primary digest; an additional launcher key must never gain that right.
    let primary = rand::random::<[u8; 32]>().to_vec();
    sqlx::query("INSERT INTO of_native_legacy_profiles(uid,needs_binding,local_origin,key_hashes) VALUES($1,false,false,ARRAY[$2,$3]::bytea[])
                 ON CONFLICT(uid) DO UPDATE SET key_hashes=array_append(of_native_legacy_profiles.key_hashes,$3)")
        .bind(uid).bind(primary).bind(digest).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail) VALUES('db:'||session_user,'issue-profile',$1,'complete','')")
        .bind(uid).execute(&mut *tx).await?;
    publish(
        &target,
        &json!({"realm":accounts::REALM,"slot":slot,"profile_key":key,"nickname":display}),
    )?;
    // If the commit acknowledgement is lost, retain the already-published private file.
    // This ordering cannot leave an active credential with a missing output file.
    tx.commit()
        .await
        .context("credential was written; verify its login before reissuing")?;
    println!(
        "Additional private game profile written to {}",
        target.display()
    );
    Ok(())
}
