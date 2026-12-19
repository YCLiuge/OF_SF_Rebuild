use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use sqlx::{Connection, PgConnection};
use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use url::Url;

fn tool(name: &str) -> PathBuf {
    let mut file = PathBuf::from(name);
    if cfg!(windows) {
        file.set_extension("exe");
    }
    env::var_os("OFSF_PG_BIN")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(file)
}
fn command(name: &str, dsn: &str) -> Result<Command> {
    let mut uri = Url::parse(dsn).context("invalid PostgreSQL URI")?;
    ensure!(
        matches!(uri.scheme(), "postgres" | "postgresql"),
        "expected PostgreSQL URI"
    );
    let mut cmd = Command::new(tool(name));
    if let Some(password) = uri.password() {
        let password = percent_encoding::percent_decode_str(password)
            .decode_utf8()
            .context("invalid URI password encoding")?;
        cmd.env("PGPASSWORD", password.as_ref());
        uri.set_password(None)
            .map_err(|_| anyhow::anyhow!("invalid URI credentials"))?;
    }
    let options: Vec<_> = uri
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    uri.set_query(None);
    for (key, value) in options {
        match key.as_str() {
            "password" => {
                cmd.env("PGPASSWORD", value);
            }
            "sslpassword" => bail!("use a password agent for encrypted PostgreSQL client keys"),
            _ => {
                uri.query_pairs_mut().append_pair(&key, &value);
            }
        }
    }
    cmd.env_remove("OFSF_DATABASE_URL")
        .env_remove("OFSF_OPERATOR_DATABASE_URL")
        .env_remove("OFSF_ADMIN_INITIAL_PASSWORD")
        .env_remove("OF_ADMIN_TOKEN");
    cmd.arg("--no-password").arg("--dbname").arg(uri.as_str());
    Ok(cmd)
}
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
impl Stage {
    fn publish(&self, target: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
            let wide = |p: &Path| {
                p.as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect::<Vec<_>>()
            };
            let (from, to) = (wide(&self.0), wide(target));
            // Same volume, no REPLACE_EXISTING flag. The rename is write-through.
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
                return Err(io::Error::last_os_error())
                    .context("could not publish archive without replacing destination");
            }
        }
        #[cfg(not(windows))]
        {
            fs::hard_link(&self.0, target)
                .context("could not publish archive without replacing destination")?;
            let parent = self.0.parent().expect("stage has a containing directory");
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}
fn dump(dsn: &str, target: &Path, snapshot: &str) -> Result<Stage> {
    ensure!(!target.try_exists()?, "destination archive already exists");
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let path = parent.join(format!(
        ".ofsf-backup-{:032x}.partial",
        rand::random::<u128>()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let handle = options.open(&path)?;
    let stage = Stage(path);
    let status = command("pg_dump", dsn)?
        .args(["--format=custom", "--no-owner", "--no-privileges"])
        .arg("--snapshot")
        .arg(snapshot)
        .stdin(Stdio::null())
        .stdout(Stdio::from(handle.try_clone()?))
        .status()
        .context("could not run pg_dump; install PostgreSQL client tools or set OFSF_PG_BIN")?;
    ensure!(status.success(), "pg_dump failed");
    handle.sync_all()?;
    drop(handle);
    Ok(stage)
}
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        // Closing the writer without COMMIT rolls back the destination. Reap
        // both tools even if the source archive or destination connection fails.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The renderer emits an explicit outer transaction. Hold its footer so the
// writer sees COMMIT only after pg_restore exits successfully. The deferred FK
// also prevents an unexpected earlier COMMIT from making any changes durable.
fn relay_body(source: &mut impl Read, writer: &mut impl Write) -> io::Result<Vec<u8>> {
    const KEEP: usize = 8192;
    let mut tail = Vec::with_capacity(KEEP + 64 * 1024);
    let mut block = [0; 64 * 1024];
    loop {
        let n = source.read(&mut block)?;
        if n == 0 {
            return Ok(tail);
        }
        tail.extend_from_slice(&block[..n]);
        if tail.len() > KEEP {
            let n = tail.len() - KEEP;
            writer.write_all(&tail[..n])?;
            tail.copy_within(n.., 0);
            tail.truncate(KEEP);
        }
    }
}

fn restore(dsn: &str, source: &Path) -> Result<()> {
    let source = source.canonicalize()?;
    ensure!(source.is_file(), "archive is not a regular file");
    let list = Command::new(tool("pg_restore"))
        .arg("--list")
        .arg(&source)
        .stdin(Stdio::null())
        .output()
        .context("could not run pg_restore; install PostgreSQL client tools or set OFSF_PG_BIN")?;
    ensure!(
        list.status.success()
            && String::from_utf8_lossy(&list.stdout)
                .lines()
                .any(|line| line.contains(" TABLE public of_native_players ")),
        "expected a PostgreSQL custom-format native realm archive"
    );
    let mut signature = [0; 5];
    File::open(&source)?.read_exact(&mut signature)?;
    ensure!(
        &signature == b"PGDMP",
        "expected PostgreSQL custom-format archive"
    );
    let mut writer = Running(
        command("psql", dsn)?
            .args([
                "-X",
                "--quiet",
                "--tuples-only",
                "--no-align",
                "--set",
                "ON_ERROR_STOP=1",
                "--file=-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not run psql; install PostgreSQL client tools or set OFSF_PG_BIN")?,
    );
    let mut input = writer.0.stdin.take().expect("piped psql input");
    let reply = writer.0.stdout.take().expect("piped psql output");
    let marker = format!("ofsf_restore_ready_{:032x}", rand::random::<u128>());
    let expected = marker.clone();
    // Drain output concurrently with input. After the final statement executes,
    // an authenticated response on this very writer authorizes sending COMMIT.
    let ready = std::thread::spawn(move || -> Result<()> {
        let mut reader = BufReader::new(reply);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            let body = line.strip_suffix(b"\n").unwrap_or(&line);
            if body.strip_suffix(b"\r").unwrap_or(body) == expected.as_bytes() {
                return Ok(());
            }
            line.clear();
        }
        bail!("database writer stopped before confirming restored data")
    });
    // Acquire and check on the writer itself. READ COMMITTED gives the
    // emptiness query a fresh snapshot after the lease has been acquired.
    writeln!(
        input,
        "BEGIN ISOLATION LEVEL READ COMMITTED;
        DO $$ BEGIN IF NOT pg_try_advisory_xact_lock(6177445104) THEN
            RAISE EXCEPTION 'stop the realm before executing offline management operations';
        END IF; END $$;
        DO $$ BEGIN IF NOT ({}) THEN
            RAISE EXCEPTION 'restore requires an empty destination database';
        END IF; END $$;
        SET LOCAL client_min_messages=error;
        CREATE TEMP TABLE ofsf_restore_ready (flag integer PRIMARY KEY) ON COMMIT DROP;
        CREATE TEMP TABLE ofsf_restore_gate (flag integer REFERENCES pg_temp.ofsf_restore_ready DEFERRABLE INITIALLY DEFERRED) ON COMMIT DROP;
        INSERT INTO pg_temp.ofsf_restore_gate VALUES(1);",
        include_str!("../empty_database.sql")
    )?;
    let mut renderer = Running(
        Command::new(tool("pg_restore"))
            .args([
                "--file=-",
                "--single-transaction",
                "--no-owner",
                "--no-privileges",
                "--no-tablespaces",
            ])
            .arg(source)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not run pg_restore")?,
    );
    let mut output = renderer.0.stdout.take().expect("piped pg_restore output");
    let tail = relay_body(&mut output, &mut input).context("restore SQL stream interrupted")?;
    ensure!(
        renderer.0.wait()?.success(),
        "pg_restore could not render the complete archive"
    );
    // psql may process buffered SQL after loss of the parent. EOF alone must
    // never commit it. This final command is sent only after a complete render.
    const COMMIT: &[u8] = b"\nCOMMIT;";
    let commit = tail
        .windows(COMMIT.len())
        .rposition(|part| part == COMMIT)
        .context("missing pg_restore transaction footer")?;
    const BANNER: &[u8] = b"-- PostgreSQL database dump complete";
    ensure!(
        tail[commit..]
            .windows(BANNER.len())
            .any(|part| part == BANNER),
        "incomplete pg_restore transaction footer"
    );
    input.write_all(&tail[..commit])?;
    input.write_all(b"\nINSERT INTO pg_temp.ofsf_restore_ready VALUES(1);\nINSERT INTO public.of_native_management_audit(actor,operation,uid,outcome,detail) VALUES('db:'||session_user,'state.restore',NULL,'complete','');\n")?;
    writeln!(input, "SELECT '{marker}';")?;
    input.flush()?;
    ready
        .join()
        .map_err(|_| anyhow::anyhow!("psql output reader stopped"))??;
    input.write_all(&tail[commit..])?;
    drop(input);
    ensure!(
        writer.0.wait()?.success(),
        "PostgreSQL restore transaction failed"
    );
    Ok(())
}

async fn backup(owner: &mut PgConnection, dsn: &str, target: &Path) -> Result<()> {
    let held: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(6177445104)")
        .fetch_one(&mut *owner)
        .await?;
    ensure!(
        held,
        "stop the realm before executing offline management operations"
    );
    let mut tx = owner.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let known: bool =
        sqlx::query_scalar("SELECT to_regclass('public.of_native_players') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
    ensure!(known, "selected database does not contain a native realm");
    let snapshot: String = sqlx::query_scalar("SELECT pg_export_snapshot()")
        .fetch_one(&mut *tx)
        .await?;
    let (uri, file) = (dsn.to_owned(), target.to_owned());
    let stage = tokio::task::spawn_blocking(move || dump(&uri, &file, &snapshot)).await??;
    // A disconnected lease owner cannot confirm the exported snapshot. Keep the
    // candidate private until the original connection acknowledges that commit.
    tx.commit().await?;
    stage.publish(target)?;
    sqlx::query("INSERT INTO public.of_native_management_audit(actor,operation,uid,outcome,detail) VALUES('db:'||session_user,'state.backup',NULL,'complete','')").execute(owner).await
        .context("archive published; could not finalize backup audit")?;
    Ok(())
}
pub(crate) async fn offline_command(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let op = args
        .next()
        .and_then(|v| v.into_string().ok())
        .context("expected state.backup or state.restore")?;
    if matches!(op.as_str(), "issue-profile" | "export-player") {
        return super::profile_issue::command(args).await;
    }
    use super::registry::{self, Handler, Offline};
    let Some(Handler::Offline(operation)) = registry::get(&op).map(|item| item.handler) else {
        bail!("unknown offline operation");
    };
    if operation == Offline::Rules {
        ensure!(
            args.next().as_deref() == Some(std::ffi::OsStr::new("--settings")),
            "expected --settings JSON_FILE"
        );
        let path = PathBuf::from(args.next().context("expected JSON file")?);
        ensure!(args.next().is_none(), "unexpected arguments");
        return super::rules::offline(&path).await;
    }
    ensure!(
        args.next().as_deref() == Some(std::ffi::OsStr::new("--archive")),
        "expected --archive PATH"
    );
    let archive = PathBuf::from(args.next().context("expected archive path")?);
    ensure!(args.next().is_none(), "unexpected arguments");
    let dsn = env::var("OFSF_DATABASE_URL").context("set OFSF_DATABASE_URL")?;
    let mut lock = PgConnection::connect(&dsn)
        .await
        .context("connect to selected realm")?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut lock)
        .await?;
    match operation {
        Offline::Backup => {
            backup(&mut lock, &dsn, &archive).await?;
            lock.close().await?;
        }
        Offline::Restore => {
            lock.close().await?;
            let target = archive.clone();
            tokio::task::spawn_blocking(move || restore(&dsn, &target)).await??;
        }
        Offline::Rules => unreachable!("handled before connecting to the archive database"),
    }
    println!(
        "{}",
        json!({"apiVersion":"overfield.admin/v1","ok":true,"result":{"archive":archive,"state":database,"operation":op}})
    );
    Ok(())
}
