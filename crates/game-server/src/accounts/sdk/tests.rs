use super::*;
use std::{path::PathBuf, process::Command, sync::Arc};
use tokio::sync::watch;

// An in-process synthetic issuer is the only transport available to test builds.
pub(super) async fn verify(uid: &str, proof: &str) -> bool {
    !uid.is_empty() && proof == format!("synthetic-{uid}")
}

#[test]
fn exact_product_listener_and_issuer_reply() {
    let local = "127.0.0.1".parse().unwrap();
    assert_eq!(validate_config(local, "", "1").unwrap(), None);
    assert_eq!(validate_config(local, URL, "0").unwrap(), Some(false));
    assert!(validate_config("0.0.0.0".parse().unwrap(), URL, "1").is_err());
    assert!(validate_config(local, "https://example.org/", "1").is_err());
    assert!(validate_config(local, URL, "true").is_err());
    let good = br#"{"status":true,"data":{"uid":"19372"}}"#;
    let mut bytes =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", good.len()).into_bytes();
    bytes.extend(good);
    assert_eq!(issuer::verified_response("19372", &bytes), Some(true));
    assert_eq!(issuer::verified_response("123", &bytes), Some(false));
    assert_eq!(
        issuer::verified_response("19372", b"HTTP/1.1 301 Redirect\r\n\r\n"),
        Some(false)
    );
    assert_eq!(
        issuer::verified_response("19372", b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{}"),
        None
    );
    let chunked = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        good.len(),
        std::str::from_utf8(good).unwrap()
    );
    assert_eq!(
        issuer::verified_response("19372", chunked.as_bytes()),
        Some(true)
    );
    assert!(issuer::verified_response("19372", &chunked.as_bytes()[..chunked.len() - 2]).is_none());
    assert!(subject(b"salt", "anonymous/another").is_none());
    assert_ne!(subject(b"a", "1"), subject(b"b", "1"));
}

#[tokio::test]
async fn unix_transport_sends_only_the_two_encoded_fields() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    // Typecheck the actual platform TLS wrapper here as well; no network endpoint is contacted.
    let _wrapper = issuer::verify;
    let (client, server) = tokio::io::duplex(4096);
    let fake = tokio::spawn(async move {
        let mut conn = BufReader::new(server);
        let mut line = String::new();
        let mut length = 0usize;
        conn.read_line(&mut line).await.unwrap();
        assert_eq!(line, "POST /webapi/checkUserInfo HTTP/1.1\r\n");
        loop {
            line.clear();
            conn.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.strip_prefix("Content-Length: ") {
                length = v.trim().parse::<usize>().unwrap();
            }
        }
        let mut body = vec![0; length];
        conn.read_exact(&mut body).await.unwrap();
        assert_eq!(&body, b"uid=19372&token=local%26value");
        let body = br#"{"status":true,"data":{"uid":19372}}"#;
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        conn.get_mut().write_all(head.as_bytes()).await.unwrap();
        conn.get_mut().write_all(body).await.unwrap();
    });
    assert!(issuer::exchange(client, "19372", "local&value")
        .await
        .unwrap());
    fake.await.unwrap();
}

async fn original_client(rt: Arc<crate::runtime::Runtime>, legacy: PathBuf) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let (stop, rx) = watch::channel(false);
    let server = tokio::spawn(crate::network::serve(listener, rt.clone(), 32, rx));
    let status = tokio::task::spawn_blocking(move || {
        let client =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/rust_sdk_client.py");
        Command::new("python")
            .arg(client)
            .arg(legacy)
            .arg(port.to_string())
            .status()
    })
    .await??;
    stop.send(true)?;
    server.await??;
    anyhow::ensure!(status.success(), "original native wire acceptance failed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "uses a disposable PostgreSQL database and the original client's wire fixtures"]
async fn retail_wire_and_bound_only_mode() -> anyhow::Result<()> {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    // SDK mode is process-wide. It must not route unrelated native login tests
    // through the SDK launcher when the integration suite runs in one process.
    if std::env::var_os("OFSF_TEST_SDK_CHILD").is_none() {
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "accounts::sdk::tests::retail_wire_and_bound_only_mode",
                   "--ignored", "--nocapture"])
            .env("OFSF_TEST_SDK_CHILD", "1")
            .status()?;
        anyhow::ensure!(status.success(), "isolated SDK acceptance failed");
        return Ok(());
    }
    let base = std::env::var("OFSF_DATABASE_URL")?.parse::<PgConnectOptions>()?;
    let legacy = std::env::var_os("OFSF_RESOURCES")
        .map(PathBuf::from)
        .and_then(|root| root.parent().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../OverField-Server"))
        .canonicalize()?;
    if let Ok(database) = std::env::var("OFSF_TEST_SDK_RESTART_DB") {
        anyhow::ensure!(
            database.starts_with("sdk_accept_")
                && database
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || v == b'_'),
            "invalid test database"
        );
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect_with(base.database(&database))
            .await?;
        let rt =
            Arc::new(crate::runtime::Runtime::open(pool.clone(), &legacy.join("resources")).await?);
        let key: Vec<u8> =
            sqlx::query_scalar("SELECT salt FROM of_native_sdk_salt WHERE singleton")
                .fetch_one(&pool)
                .await?;
        assert!(SETTINGS
            .set(Config {
                salt: key,
                create: false
            })
            .is_ok());
        return original_client(rt, legacy).await;
    }
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await?;
    let name = format!("sdk_accept_{:016x}", rand::random::<u64>());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await?;
    let result: anyhow::Result<()> = async {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .connect_with(base.database(&name))
            .await?;
        let rt =
            Arc::new(crate::runtime::Runtime::open(pool.clone(), &legacy.join("resources")).await?);
        let mut tx = pool.begin().await?;
        let key = salt(&mut tx).await?;
        tx.commit().await?;
        let closed = Config {
            salt: key.clone(),
            create: false,
        };
        let loopback = "127.0.0.1".parse()?;
        for (ip, uid, token) in [
            (loopback, "unbound", "synthetic-unbound"),
            ("192.0.2.1".parse()?, "ghost", "synthetic-ghost"),
            (loopback, "abc", "oft_private"),
        ] {
            let result = verified(&rt.accounts, &closed, ip, uid, token, |_, _| async {
                panic!("must reject locally")
            })
            .await;
            assert!(matches!(result, Ok(None)));
        }
        assert!(SETTINGS
            .set(Config {
                salt: key.clone(),
                create: true
            })
            .is_ok());
        original_client(rt.clone(), legacy).await?;
        let known = verified(
            &rt.accounts,
            &closed,
            loopback,
            "19372",
            "synthetic-19372",
            |u, t| async move { verify(&u, &t).await },
        )
        .await;
        assert!(matches!(known, Ok(Some(_))));
        let hashes: Vec<Vec<u8>> = sqlx::query_scalar("SELECT subject FROM of_native_sdk_bindings")
            .fetch_all(&pool)
            .await?;
        assert_eq!(hashes.len(), 2);
        assert!(hashes.contains(&subject(&key, "19372").unwrap()));
        assert!(hashes.contains(&subject(&key, "19373").unwrap()));
        let config = Config {
            salt: key.clone(),
            create: true,
        };
        let authenticate = || {
            verified(
                &rt.accounts,
                &config,
                loopback,
                "same-new",
                "synthetic-same-new",
                |u, t| async move { verify(&u, &t).await },
            )
        };
        let (a, b, c) = tokio::join!(authenticate(), authenticate(), authenticate());
        let ids = [a, b, c].map(|p| p.ok().flatten().expect("verified").uid);
        assert_eq!(ids, [ids[0]; 3]);
        drop(rt);
        pool.close().await;
        let db_name = name.clone();
        let status = tokio::task::spawn_blocking(move || {
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "accounts::sdk::tests::retail_wire_and_bound_only_mode",
                    "--ignored",
                    "--nocapture",
                ])
                .env("OFSF_TEST_SDK_RESTART_DB", db_name)
                .status()
        })
        .await??;
        anyhow::ensure!(
            status.success(),
            "newly started realm could not resume the old bound SDK roles"
        );
        Ok(())
    }
    .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await?;
    result
}
