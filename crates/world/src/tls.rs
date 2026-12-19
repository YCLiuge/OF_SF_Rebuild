use crate::Topology;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs::File, io::BufReader, sync::Arc};
use tokio_rustls::{
    rustls::{
        self,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{self, WebPkiSupportedAlgorithms},
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::danger::{ClientCertVerified, ClientCertVerifier},
        CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme,
    },
    TlsAcceptor, TlsConnector,
};
use x509_parser::prelude::{FromDer, X509Certificate};

#[derive(Debug)]
struct Leaf {
    from: i64,
    until: i64,
    client: bool,
    server: bool,
}

// The world manifest explicitly trusts individual certificates, including
// CA-signed leaves whose issuing CA is not distributed. Trusting the issuer
// instead would authorize unrelated nodes. rustls still verifies possession
// of the leaf's private key on every TLS handshake.
#[derive(Debug)]
struct Peers {
    trusted: HashMap<[u8; 32], Leaf>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl Peers {
    fn verify(&self, cert: &CertificateDer<'_>, now: UnixTime, server: bool) -> Result<(), Error> {
        let pin: [u8; 32] = Sha256::digest(cert.as_ref()).into();
        let leaf = self
            .trusted
            .get(&pin)
            .ok_or(CertificateError::UnknownIssuer)?;
        let now = i64::try_from(now.as_secs()).map_err(|_| CertificateError::Expired)?;
        if now < leaf.from {
            return Err(CertificateError::NotValidYet.into());
        }
        if now > leaf.until {
            return Err(CertificateError::Expired.into());
        }
        if !(if server { leaf.server } else { leaf.client }) {
            return Err(CertificateError::InvalidPurpose.into());
        }
        Ok(())
    }
}

macro_rules! certificate_verify_signature {
    () => {
        fn verify_tls12_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls12_signature(msg, cert, sig, &self.algorithms)
        }
        fn verify_tls13_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls13_signature(msg, cert, sig, &self.algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.algorithms.supported_schemes()
        }
    };
}

impl ClientCertVerifier for Peers {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        _chain: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.verify(cert, now, false)?;
        Ok(ClientCertVerified::assertion())
    }
    certificate_verify_signature!();
}

impl ServerCertVerifier for Peers {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.verify(cert, now, true)?;
        webpki::EndEntityCert::try_from(cert)
            .map_err(|_| CertificateError::BadEncoding)?
            .verify_is_valid_for_subject_name(name)
            .map_err(|_| CertificateError::NotValidForName)?;
        Ok(ServerCertVerified::assertion())
    }
    certificate_verify_signature!();
}

pub(crate) fn configure(t: &Topology) -> Result<(TlsConnector, TlsAcceptor)> {
    let client_builder = rustls::ClientConfig::builder();
    let provider = client_builder.crypto_provider().clone();
    let mut trusted = HashMap::new();
    for (pin, node) in &t.pins {
        let der = &t.nodes[node].cert;
        webpki::EndEntityCert::try_from(der)
            .with_context(|| format!("invalid leaf for world node {node}"))?;
        let (rest, cert) = X509Certificate::from_der(der)?;
        ensure!(rest.is_empty(), "trailing data in node certificate");
        // x509-parser detects duplicate EKU/usage extensions. Without EKU the
        // certificate is unrestricted, as in the reference TLS context.
        let sig = cert
            .key_usage()?
            .is_none_or(|v| v.value.digital_signature());
        let eku = cert.extended_key_usage()?;
        if node != &t.node_id {
            trusted.insert(
                *pin,
                Leaf {
                    from: cert.validity.not_before.timestamp(),
                    until: cert.validity.not_after.timestamp(),
                    client: sig
                        && eku
                            .as_ref()
                            .is_none_or(|v| v.value.client_auth || v.value.any),
                    server: sig
                        && eku
                            .as_ref()
                            .is_none_or(|v| v.value.server_auth || v.value.any),
                },
            );
        }
    }
    let verifier = Arc::new(Peers {
        trusted,
        algorithms: provider.signature_verification_algorithms,
    });
    let key = rustls_pemfile::private_key(&mut BufReader::new(File::open(&t.key)?))?
        .context("missing world node private key")?;
    let chain = vec![t.nodes[&t.node_id].cert.clone()];
    let mut client = client_builder
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_client_auth_cert(chain.clone(), key.clone_key())?;
    client.resumption = rustls::client::Resumption::disabled();
    let mut server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)?;
    server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    server.send_tls13_tickets = 0;
    Ok((
        TlsConnector::from(Arc::new(client)),
        TlsAcceptor::from(Arc::new(server)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leaf_validity_uses_local_tls_time_and_exact_peer_pin() {
        let cert = CertificateDer::from(&b"example leaf"[..]);
        let pin: [u8; 32] = Sha256::digest(cert.as_ref()).into();
        let peers = Peers {
            trusted: HashMap::from([(
                pin,
                Leaf {
                    from: 100,
                    until: 200,
                    client: true,
                    server: false,
                },
            )]),
            algorithms: rustls::ClientConfig::builder()
                .crypto_provider()
                .signature_verification_algorithms,
        };
        let at = |seconds| UnixTime::since_unix_epoch(std::time::Duration::from_secs(seconds));
        assert!(peers.verify(&cert, at(99), false).is_err());
        assert!(peers.verify(&cert, at(100), false).is_ok());
        assert!(peers.verify(&cert, at(200), false).is_ok());
        assert!(peers.verify(&cert, at(201), false).is_err());
        assert!(peers.verify(&cert, at(150), true).is_err());
        let other = CertificateDer::from(&b"unrelated leaf"[..]);
        assert!(peers.verify(&other, at(150), false).is_err());
    }
}
