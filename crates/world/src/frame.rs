use anyhow::{ensure, Result};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::{fmt, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

pub(crate) const HELLO: usize = 512;
pub(crate) const MESSAGE: usize = 256 * 1024;
pub(crate) const TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const IDLE: Duration = Duration::from_secs(20);

// Duplicate keys are rejected even in nested RPC payloads, as in the original
// object_pairs_hook. serde_json also bounds the recursion depth and rejects NaN.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> Visitor<'de> for Json {
            type Value = Unique;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value with unique object keys")
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Unique, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| Unique(n.into()))
                    .ok_or_else(|| E::custom("nonfinite number"))
            }
            fn visit_str<E>(self, v: &str) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_string<E>(self, v: String) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
                let mut values = Vec::new();
                while let Some(Unique(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Unique(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
                let mut values = Map::new();
                while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
                    if values.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate world JSON key"));
                    }
                }
                Ok(Unique(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Json)
    }
}

pub(crate) fn object(bytes: &[u8]) -> Result<Value> {
    let Unique(value) = serde_json::from_slice(bytes)?;
    ensure!(value.is_object(), "expected a world message");
    Ok(value)
}

pub(crate) async fn read<S: AsyncRead + Unpin>(
    stream: &mut S,
    limit: usize,
    first_byte: Duration,
) -> Result<Value> {
    let mut prefix = [0; 4];
    timeout(first_byte, stream.read_exact(&mut prefix[..1])).await??;
    // A stalled stream cannot stretch the deadline by sending one byte at a time.
    timeout(TIMEOUT, async {
        stream.read_exact(&mut prefix[1..]).await?;
        let size = u32::from_be_bytes(prefix) as usize;
        ensure!((1..=limit).contains(&size), "invalid world frame length");
        let mut bytes = vec![0; size];
        stream.read_exact(&mut bytes).await?;
        object(&bytes)
    })
    .await?
}

fn encode(value: &Value, limit: usize) -> Result<Vec<u8>> {
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, value)?;
    let size = frame.len() - 4;
    ensure!(size <= limit, "world frame too large");
    frame[..4].copy_from_slice(&(size as u32).to_be_bytes());
    Ok(frame)
}

async fn write<S: AsyncWrite + Unpin>(stream: &mut S, frame: &[u8]) -> Result<()> {
    timeout(TIMEOUT, async {
        stream.write_all(frame).await?;
        stream.flush().await
    })
    .await??;
    Ok(())
}

pub(crate) async fn send<S: AsyncWrite + Unpin>(
    stream: &mut S,
    value: &Value,
    limit: usize,
) -> Result<()> {
    write(stream, &encode(value, limit)?).await
}

pub(crate) async fn send_reply<S: AsyncWrite + Unpin>(stream: &mut S, value: &Value) -> Result<()> {
    // A handler can produce a snapshot exceeding the legacy wire limit. Reject
    // that RPC while preserving the stream for other rooms, as in World.accept.
    match encode(value, MESSAGE) {
        Ok(frame) => write(stream, &frame).await,
        Err(_) => send(stream, &serde_json::json!({"error":"rejected"}), MESSAGE).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_object_rules_and_epochs() {
        assert!(object(br#"{"rpc":{"a":1,"a":2}}"#).is_err());
        assert!(object(br#"{"epoch":NaN}"#).is_err());
        assert!(object(b"[]").is_err());
        assert_eq!(
            object(br#"{"epoch":9223372036854775807}"#).unwrap()["epoch"].as_i64(),
            Some(i64::MAX)
        );
    }

    #[tokio::test]
    async fn partial_frames_and_idle_peers_have_deadlines() {
        let (mut read_end, mut write_end) = tokio::io::duplex(16);
        assert!(read(&mut read_end, HELLO, Duration::from_millis(10))
            .await
            .is_err());
        write_end.write_all(&[0, 0, 2, 1]).await.unwrap();
        assert!(read(&mut read_end, HELLO, TIMEOUT).await.is_err());
        write_end.write_all(&[0, 0, 0, 3, b'{']).await.unwrap();
        drop(write_end);
        assert!(read(&mut read_end, HELLO, TIMEOUT).await.is_err());
    }

    #[tokio::test]
    async fn oversized_reply_does_not_drop_next_exchange() {
        let (mut read_end, mut write_end) = tokio::io::duplex(256);
        send_reply(
            &mut write_end,
            &serde_json::json!({"ok":"x".repeat(MESSAGE)}),
        )
        .await
        .unwrap();
        send_reply(&mut write_end, &serde_json::json!({"ok":{}}))
            .await
            .unwrap();
        assert_eq!(
            read(&mut read_end, MESSAGE, TIMEOUT).await.unwrap(),
            serde_json::json!({"error":"rejected"})
        );
        assert_eq!(
            read(&mut read_end, MESSAGE, TIMEOUT).await.unwrap(),
            serde_json::json!({"ok":{}})
        );
    }
}
