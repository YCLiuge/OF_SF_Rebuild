//! Trust comes from the listener that accepted the socket. Proxy headers do not affect it.
use super::Fault;
use anyhow::{ensure, Result};

pub(super) struct Endpoint {
    pub cookie_name: String,
    authority: Option<String>,
}

impl Endpoint {
    pub fn loopback(port: u16) -> Self {
        Self {
            cookie_name: format!("of_admin_{port}"),
            authority: None,
        }
    }
    pub fn https(port: u16, origin: &str) -> Result<Self> {
        let url = url::Url::parse(origin)?;
        ensure!(url.scheme()=="https" && url.host().is_some() && url.username().is_empty() &&
            url.password().is_none() && url.path()=="/" && url.query().is_none() && url.fragment().is_none(),
            "OFSF_ADMIN_HTTPS_ORIGIN must be one HTTPS origin without credentials, path, query or fragment");
        let authority = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        Ok(Self {
            authority: Some(authority),
            cookie_name: format!("of_admin_tls_{port}"),
        })
    }
    pub fn secure(&self) -> bool {
        self.authority.is_some()
    }
    pub fn origin(&self, host: &str) -> Result<String, Fault> {
        let bad = Fault(400, "invalid_host");
        if let Some(authority) = &self.authority {
            let default_port = host.strip_suffix(":443");
            let standard = !authority.contains(':') || authority.ends_with(']');
            if host.eq_ignore_ascii_case(authority)
                || standard && default_port.is_some_and(|h| h.eq_ignore_ascii_case(authority))
            {
                return Ok(format!("https://{authority}"));
            }
        } else {
            let (name, port) = if let Some(suffix) = host.strip_prefix("[::1]") {
                ("[::1]", suffix)
            } else {
                let end = host.find(':').unwrap_or(host.len());
                host.split_at(end)
            };
            let local = name.eq_ignore_ascii_case("localhost")
                || name == "[::1]"
                || name
                    .parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|ip| ip.is_loopback());
            let port_ok = port.is_empty()
                || port.strip_prefix(':').is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes().all(|c| c.is_ascii_digit())
                        && s.parse::<u16>().is_ok_and(|n| n > 0)
                });
            if local && port_ok {
                return Ok(format!(
                    "http://{}",
                    host.strip_suffix(":80").unwrap_or(host)
                ));
            }
        }
        Err(bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forwarded_ports_and_tls_authorities_are_listener_specific() {
        let local = Endpoint::loopback(18991);
        for host in ["localhost:47111", "127.0.0.1:40000", "[::1]:55555"] {
            assert_eq!(local.origin(host).unwrap(), format!("http://{host}"));
        }
        for host in [
            "manager.example",
            "127.0.0.1:0",
            "localhost:65536",
            "localhost@server.example",
            "[::1]:abc",
        ] {
            assert!(local.origin(host).is_err());
        }
        let tls = Endpoint::https(18443, "https://manager.example:9443").unwrap();
        assert!(tls.origin("manager.example:9443").is_ok());
        assert!(tls.origin("manager.example:9443:443").is_err());
        assert!(tls.origin("127.0.0.1:18443").is_err());
        let default = Endpoint::https(18443, "https://manager.example").unwrap();
        assert_eq!(
            default.origin("manager.example:443").unwrap(),
            "https://manager.example"
        );
    }
}
