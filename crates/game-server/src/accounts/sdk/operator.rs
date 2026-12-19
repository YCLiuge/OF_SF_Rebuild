use super::*;
use anyhow::{ensure, Context};
use serde_json::Value;
use std::{
    ffi::OsString,
    io::{IsTerminal, Read, Write},
    path::PathBuf,
};
use subtle::ConstantTimeEq;
#[cfg(windows)]
struct Echo(windows_sys::Win32::Foundation::HANDLE, u32);
#[cfg(windows)]
impl Echo {
    fn hide() -> std::io::Result<Self> {
        use windows_sys::Win32::System::Console::*;
        let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode = 0;
        if unsafe { GetConsoleMode(h, &mut mode) } == 0
            || unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(h, mode))
    }
}
#[cfg(windows)]
impl Drop for Echo {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleMode(self.0, self.1);
        }
    }
}
#[cfg(not(windows))]
struct Echo;
#[cfg(not(windows))]
impl Echo {
    fn hide() -> std::io::Result<Self> {
        if !std::process::Command::new("stty")
            .arg("-echo")
            .status()?
            .success()
        {
            return Err(std::io::Error::other("terminal echo could not be disabled"));
        }
        Ok(Self)
    }
}
#[cfg(not(windows))]
impl Drop for Echo {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty").arg("echo").status();
    }
}
fn read_uid() -> anyhow::Result<String> {
    let terminal = std::io::stdin().is_terminal();
    let _echo = if terminal {
        eprint!("QuickSDK UID (hidden input): ");
        std::io::stderr().flush()?;
        Some(Echo::hide()?)
    } else {
        None
    };
    let mut text = String::new();
    use std::io::BufRead;
    std::io::stdin().lock().take(260).read_line(&mut text)?;
    if terminal {
        eprintln!()
    }
    Ok(text.trim().to_owned())
}
pub(crate) async fn command(
    args: impl Iterator<Item = OsString>,
    remove: bool,
) -> anyhow::Result<()> {
    let files: Vec<_> = args.collect();
    let p = match files.as_slice() {
        [file] => PathBuf::from(file),
        [flag, file] if flag == "--profile" => PathBuf::from(file),
        _ => anyhow::bail!("provide one private profile file using --profile FILE"),
    };
    let mut f = std::fs::File::open(p)?;
    let mut data = Vec::new();
    (&mut f).take(16385).read_to_end(&mut data)?;
    ensure!(data.len() <= 16384, "invalid private profile file");
    let saved: Value = serde_json::from_slice(&data)?;
    ensure!(
        saved["realm"] == crate::accounts::REALM,
        "invalid profile realm"
    );
    let slot = saved["slot"].as_str().context("invalid private profile")?;
    let secret = saved["profile_key"]
        .as_str()
        .context("invalid private profile")?;
    ensure!(
        slot.len() == 36
            && slot.starts_with("ofp_")
            && slot[4..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && secret.len() == 47
            && secret.starts_with("ofk_")
            && secret[4..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid private profile"
    );
    let sdk = read_uid()?;
    let dsn = std::env::var("OFSF_DATABASE_URL").context("OFSF_DATABASE_URL is required")?;
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&dsn)
        .await?;
    let mut tx = db.begin().await?;
    crate::realm_lease::operator(&mut tx).await?;
    ensure!(
        sqlx::query_scalar::<_, bool>(
            "SELECT to_regclass('public.of_native_pending_import') IS NULL"
        )
        .fetch_one(&mut *tx)
        .await?,
        "unfinished offline import"
    );
    let value = salt(&mut tx).await?;
    let hash = subject(&value, &sdk).context("invalid SDK user ID")?;
    // The first hash is the original private profile. Additional issued game keys can log
    // into that profile but did not authorize binding an external account in the old service.
    let (id, primary): (i64, Vec<u8>) = sqlx::query_as("SELECT p.uid,l.key_hashes[1] FROM of_native_players p JOIN of_native_legacy_profiles l USING(uid) WHERE p.slot=$1 FOR NO KEY UPDATE OF p").bind(slot).fetch_optional(&mut *tx).await?.context("profile proof did not authorize this role")?;
    let digest = crate::accounts::digest(secret);
    ensure!(
        bool::from(primary.as_slice().ct_eq(&digest)),
        "profile proof did not authorize this role"
    );
    if remove {
        ensure!(
            sqlx::query("DELETE FROM of_native_sdk_bindings WHERE subject=$1 AND uid=$2")
                .bind(hash)
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                == 1,
            "selected binding does not exist"
        );
    } else {
        sqlx::query("INSERT INTO of_native_sdk_bindings VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(&hash)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        ensure!(
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM of_native_sdk_bindings WHERE subject=$1 AND uid=$2)"
            )
            .bind(hash)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?,
            "SDK or private profile already has a different binding"
        );
    }
    tx.commit().await?;
    println!("Private realm binding updated.");
    Ok(())
}
