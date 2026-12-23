use anyhow::Result;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{aws_lc_rs::default_provider, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    version::TLS13,
};
use session::{Identity, fingerprint};
use std::sync::Arc;

#[derive(Debug)]
pub(super) enum Trust {
    Pair,
    #[cfg(target_os = "linux")]
    ComputerPair,
    MobilePair,
    Service {
        devices: tokio::sync::watch::Receiver<Vec<session::Peer>>,
        fec: bool,
    },
    Pinned {
        pins: Vec<String>,
        routes: bool,
        fec: bool,
    },
}

type Cert<'a> = CertificateDer<'a>;

// Solo los saludos con rutas añaden 10 bytes en /3. El extremo antiguo
// negocia /2 directamente, sin probar otro saludo ni abrir otra sesión.
const WAKE: &[u8] = b"vano-desktop/3";
const FEC: &[u8] = b"vano-desktop/4";
const MOBILE: &[u8] = b"vano-mobile-pair/1";

fn negotiated(conn: &quinn::Connection, choices: &[&[u8]]) -> bool {
    conn.handshake_data()
        .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .is_some_and(|data| {
            data.protocol
                .as_deref()
                .is_some_and(|p| choices.contains(&p))
        })
}

pub(super) fn wake_negotiated(conn: &quinn::Connection) -> bool {
    negotiated(conn, &[WAKE, FEC])
}

pub(super) fn fec_negotiated(conn: &quinn::Connection) -> bool {
    negotiated(conn, &[FEC])
}

pub(super) fn mobile_negotiated(conn: &quinn::Connection) -> bool {
    negotiated(conn, &[MOBILE])
}

impl Trust {
    fn alpn(&self) -> Vec<Vec<u8>> {
        vec![
            match self {
                Self::Pair => protocol::PAIR,
                #[cfg(target_os = "linux")]
                Self::ComputerPair => b"vano-pair/3",
                Self::MobilePair => MOBILE,
                Self::Service { fec: true, .. }
                | Self::Pinned {
                    routes: true,
                    fec: true,
                    ..
                } => {
                    return vec![FEC.to_vec(), WAKE.to_vec(), protocol::DESKTOP.to_vec()];
                }
                Self::Service { .. } | Self::Pinned { routes: true, .. } => {
                    return vec![WAKE.to_vec(), protocol::DESKTOP.to_vec()];
                }
                Self::Pinned { .. } => protocol::DESKTOP,
            }
            .to_vec(),
        ]
    }

    // Solo la conexión de alta admite un certificado desconocido. La prueba
    // de posesión en CertificateVerify se exige también durante el alta.
    fn check(&self, end: &Cert, chain: &[Cert]) -> Result<(), Error> {
        if !chain.is_empty()
            || end.len() > 4096
            || match self {
                Self::Pair | Self::MobilePair => false,
                #[cfg(target_os = "linux")]
                Self::ComputerPair => false,
                Self::Pinned { pins, .. } => !pins.contains(&fingerprint(end)),
                Self::Service { devices, .. } => {
                    let pin = fingerprint(end);
                    !devices.borrow().iter().any(|p| p.pin == pin)
                }
            }
        {
            return Err(Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(())
    }
}

macro_rules! signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &Cert,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Err(Error::General("se requiere TLS 1.3".into()))
        }
        fn verify_tls13_signature(
            &self,
            data: &[u8],
            cert: &Cert,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            verify_tls13_signature(
                data,
                cert,
                sig,
                &default_provider().signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    };
}

impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        end: &Cert,
        chain: &[Cert],
        _: &ServerName,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end, chain)?;
        Ok(ServerCertVerified::assertion())
    }
    signatures!();
}

impl ClientCertVerifier for Trust {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        end: &Cert,
        chain: &[Cert],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end, chain)?;
        Ok(ClientCertVerified::assertion())
    }
    signatures!();
}

pub(super) fn server(id: &Identity, trust: Trust, mobile: bool) -> Result<quinn::ServerConfig> {
    let alpn = trust.alpn();
    let mut tls = ServerConfig::builder_with_provider(default_provider().into())
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(Arc::new(trust))
        .with_single_cert(vec![id.certificate.clone()], id.key())?;
    tls.alpn_protocols = alpn;
    tls.send_tls13_tickets = 0;
    tls.max_early_data_size = 0;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.migration(false)
        .transport_config(Arc::new(super::limits(mobile)));
    Ok(cfg)
}

pub(super) fn client(id: &Identity, trust: Trust, mobile: bool) -> Result<quinn::ClientConfig> {
    let alpn = trust.alpn();
    let mut tls = ClientConfig::builder_with_provider(default_provider().into())
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(trust))
        .with_client_auth_cert(vec![id.certificate.clone()], id.key())?;
    tls.alpn_protocols = alpn;
    tls.resumption = Resumption::disabled();
    tls.enable_early_data = false;
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(Arc::new(super::limits(mobile)));
    Ok(cfg)
}

#[tokio::test]
async fn no_early_data_on_second_connection() -> Result<()> {
    use quinn::Endpoint;
    use session::Installation;
    use std::time::Duration;
    let temp = tempfile::tempdir()?;
    let host = Installation::open(&temp.path().join("host"))?;
    let viewer = Installation::open(&temp.path().join("viewer"))?;
    let addr = "127.0.0.1:0".parse()?;
    let server = Endpoint::server(
        server(
            &host.identity,
            Trust::Pinned {
                pins: vec![viewer.identity.fingerprint()],
                routes: true,
                fec: true,
            },
            false,
        )?,
        addr,
    )?;
    let mut client_ep = Endpoint::client(addr)?;
    client_ep.set_default_client_config(client(
        &viewer.identity,
        Trust::Pinned {
            pins: vec![host.identity.fingerprint()],
            routes: true,
            fec: true,
        },
        false,
    )?);
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..2 {
            let attempt = client_ep.connect(server.local_addr()?, "vano.local")?;
            let Err(full) = attempt.into_0rtt() else {
                anyhow::bail!("el cliente ofreció 0-RTT")
            };
            let accept = async { server.accept().await.unwrap().await };
            let (outgoing, incoming) = tokio::try_join!(full, accept)?;
            for conn in [&outgoing, &incoming] {
                assert!(wake_negotiated(conn));
                assert!(fec_negotiated(conn));
            }
            // Asegura un viaje completo tras el handshake antes de reconectar.
            incoming.send_datagram(b"ok".to_vec().into())?;
            assert_eq!(&outgoing.read_datagram().await?[..], b"ok");
            outgoing.close(0u32.into(), b"");
            incoming.closed().await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await?
}
