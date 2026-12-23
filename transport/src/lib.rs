pub mod camera;
pub mod clipboard;
#[cfg(target_os = "linux")]
pub mod pairing;
mod routes;
pub mod voice;
pub mod wake;
#[cfg(target_os = "linux")]
pub use routes::connect_update;
pub use routes::{Probe, Route, Routes, connect};
mod service;
mod tls;
pub mod video;
use anyhow::{Context, Result, ensure};
use quinn::{Connection, Endpoint, RecvStream, SendStream, TransportConfig};
use rustls::pki_types::CertificateDer;
pub use service::{Permissions, Service};
use session::{AccessError, Installation, Role, fingerprint};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};
use tls::Trust;
use tokio::time::timeout;

fn limits(mobile: bool) -> TransportConfig {
    let (keep_alive, idle_ms) = if mobile {
        (200, 12_000u32)
    } else {
        (1_000, 4_000u32)
    };
    let mut config = TransportConfig::default();
    // Dos cuadros clave completos, más margen para el control fiable.
    let frame = protocol::MAX_FRAME as u32;
    let window = 2 * frame + 64 * 1024;
    config
        .max_concurrent_bidi_streams(2u32.into())
        .max_concurrent_uni_streams(2u32.into())
        .send_window(window.into())
        .receive_window(window.into())
        .stream_receive_window(frame.into())
        .datagram_receive_buffer_size(Some(64 * 1024))
        .datagram_send_buffer_size(8192)
        .keep_alive_interval(Some(Duration::from_millis(keep_alive)))
        .max_idle_timeout(Some(quinn::VarInt::from_u32(idle_ms).into()));
    config
}

fn local(addr: SocketAddr) -> Result<()> {
    ensure!(
        matches!(addr.ip(), IpAddr::V4(ip) if ip.is_private() || ip.is_loopback()),
        "usa una IPv4 privada de LAN o loopback"
    );
    Ok(())
}

fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, mask: u32) -> bool {
    mask != 0 && (u32::from(a) ^ u32::from(b)) & mask == 0
}

// El alta móvil escucha en el puerto reenviado desde internet: solo admite
// un vecino privado de la misma subred, distinto de la propia dirección y
// que no sea la red ni la difusión. Loopback queda solo para las pruebas.
fn admitted(src: Ipv4Addr, dst: Ipv4Addr, mask: u32, mobile: bool) -> bool {
    let host = src.to_bits() & !mask;
    same_subnet(src, dst, mask)
        && (!mobile
            || dst.is_loopback()
            || (src.is_private() && src != dst && host != 0 && host != !mask))
}

#[cfg(any(test, not(target_os = "android")))]
fn eligible(v4: &if_addrs::Ifv4Addr, physical: bool, ip: Ipv4Addr, role: Role) -> bool {
    physical
        && v4.ip.is_private()
        && same_subnet(ip, v4.ip, u32::from(v4.netmask))
        && (role == Role::Viewer || ip == v4.ip)
        && v4.broadcast != Some(ip)
}

#[cfg(not(target_os = "android"))]
fn physical(dev: &str) -> bool {
    std::path::Path::new("/sys/class/net")
        .join(dev)
        .join("device")
        .exists()
}

// La ruta predeterminada puede ser una VPN incluso para IPv4 privadas.
// Vincular exclusivamente este socket a la interfaz directamente conectada.
fn socket(address: SocketAddr, role: Role) -> Result<(UdpSocket, u32)> {
    let IpAddr::V4(ip) = address.ip() else {
        anyhow::bail!("se requiere IPv4")
    };
    if ip.is_loopback() {
        let bind = if role != Role::Viewer {
            address
        } else {
            SocketAddr::from(([127, 0, 0, 1], 0))
        };
        return Ok((UdpSocket::bind(bind)?, 0xff000000));
    }
    // Android restringe sysfs y SO_BINDTODEVICE. El adaptador valida la ruta
    // local de la red predeterminada antes de conectar. No se fuerza otra red.
    #[cfg(target_os = "android")]
    {
        ensure!(role == Role::Viewer, "Android solo puede controlar");
        Ok((UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?, 0))
    }
    #[cfg(not(target_os = "android"))]
    {
        for interface in if_addrs::get_if_addrs()? {
            let if_addrs::IfAddr::V4(v4) = interface.addr else {
                continue;
            };
            let physical = physical(&interface.name);
            if !eligible(&v4, physical, ip, role) {
                continue;
            }
            let port = if role != Role::Viewer {
                address.port()
            } else {
                0
            };
            let udp = UdpSocket::bind((v4.ip, port))?;
            socket2::SockRef::from(&udp).bind_device(Some(interface.name.as_bytes()))?;
            eprintln!("Ruta LAN directa por {}", interface.name);
            return Ok((udp, u32::from(v4.netmask)));
        }
        anyhow::bail!("no hay una interfaz física en esa red local")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Pair,
    MobilePair,
    Desktop,
}

pub struct Pending<'a> {
    installation: &'a Installation,
    role: Role,
    mode: Mode,
    endpoint: Endpoint,
    address: SocketAddr,
    mask: u32,
    #[cfg(target_os = "linux")]
    saving: Option<tokio::sync::oneshot::Sender<()>>,
}

impl<'a> Pending<'a> {
    pub fn new(
        installation: &'a mut Installation,
        role: Role,
        mode: Mode,
        address: SocketAddr,
    ) -> Result<Self> {
        Self::on_socket(installation, role, mode, address, |_| Ok(()))
    }

    /// Permite al cliente Android vincular el socket a la red LAN verificada.
    pub fn on_socket(
        installation: &'a mut Installation,
        role: Role,
        mode: Mode,
        address: SocketAddr,
        bind: impl FnOnce(&UdpSocket) -> Result<()>,
    ) -> Result<Self> {
        local(address)?;
        let trust = match mode {
            Mode::Desktop => {
                let pins = if role == Role::Viewer {
                    installation.peer(role)?.into_iter().collect::<Vec<_>>()
                } else {
                    installation
                        .peers(role)?
                        .into_iter()
                        .map(|p| p.pin)
                        .collect()
                };
                ensure!(!pins.is_empty(), AccessError::Unpaired);
                Trust::Pinned {
                    pins,
                    routes: false,
                    fec: false,
                }
            }
            Mode::MobilePair if role != Role::Host => Trust::MobilePair,
            Mode::Pair if role != Role::MobileHost => Trust::Pair,
            _ => anyhow::bail!("alta incompatible"),
        };
        let (udp, mask) = socket(address, role)?;
        bind(&udp)?;
        let mobile =
            mode == Mode::Desktop && (role == Role::MobileHost || cfg!(target_os = "android"));
        let (server, client) = match role {
            Role::Host | Role::MobileHost => (
                Some(tls::server(&installation.identity, trust, mobile)?),
                None,
            ),
            Role::Viewer => (
                None,
                Some(tls::client(&installation.identity, trust, mobile)?),
            ),
        };
        let mut endpoint = Endpoint::new(
            Default::default(),
            server,
            udp,
            Arc::new(quinn::TokioRuntime),
        )?;
        if let Some(config) = client {
            endpoint.set_default_client_config(config)
        }
        Ok(Self {
            installation,
            role,
            mode,
            endpoint,
            address,
            mask,
            #[cfg(target_os = "linux")]
            saving: None,
        })
    }

    /// Desde LISTO el anfitrión debe terminar el guardado y el cierre QUIC,
    /// incluso si se cierra la ventana mientras espera que la red se vacíe.
    #[cfg(target_os = "linux")]
    pub fn notify_saving(&mut self) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.saving = Some(tx);
        rx
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.local_addr()?)
    }

    async fn handshake(&mut self) -> Result<(Channels, String)> {
        self.exchange(None).await
    }

    async fn exchange(&mut self, kind: Option<u8>) -> Result<(Channels, String)> {
        let mut hello: [u8; protocol::HELLO.len()] = protocol::HELLO.try_into()?;
        let (conn, mut tx, mut rx) = match self.role {
            Role::Host | Role::MobileHost => loop {
                let incoming = self.endpoint.accept().await.context("escucha cerrada")?;
                let mobile = self.mode == Mode::MobilePair;
                let origin = incoming.remote_address();
                let direct = match (origin.ip(), self.address.ip()) {
                    (IpAddr::V4(src), IpAddr::V4(dst)) => admitted(src, dst, self.mask, mobile),
                    _ => false,
                };
                if mobile && !direct {
                    incoming.ignore();
                    continue;
                }
                local(origin)?;
                ensure!(direct, "origen fuera de la LAN");
                // Un sondeo de escritorio ofrece otro ALPN. Solo una negociación
                // TLS móvil completada consume el intento, bajo el plazo original.
                let conn = if mobile {
                    let Ok(conn) = incoming.await else { continue };
                    if !tls::mobile_negotiated(&conn) {
                        continue;
                    }
                    self.endpoint.set_server_config(None);
                    conn
                } else {
                    let connecting = incoming.accept()?;
                    if self.mode != Mode::Desktop {
                        self.endpoint.set_server_config(None);
                    }
                    connecting.await?
                };
                let (tx, mut rx) = conn.accept_bi().await?;
                rx.read_exact(&mut hello).await?;
                // Una consulta de la lista tampoco consume una escucha manual.
                if self.mode == Mode::Desktop
                    && hello[0] == b'P'
                    && hello[1..] == protocol::HELLO[1..]
                {
                    conn.close(7u32.into(), b"estado");
                    continue;
                }
                if self.mode == Mode::Desktop {
                    self.endpoint.set_server_config(None);
                }
                break (conn, tx, rx);
            },
            Role::Viewer => {
                let conn = self.endpoint.connect(self.address, "vano.local")?.await?;
                let (tx, rx) = conn.open_bi().await?;
                (conn, tx, rx)
            }
        };
        let peer = authenticated(&conn, self.installation.identity.fingerprint())?;
        // El cliente siempre abre el flujo. El primer byte distingue la
        // consulta y el saludo con rutas, ambos dentro del TLS ya verificado.
        if self.role == Role::Viewer {
            hello[0] = kind.unwrap_or(protocol::HELLO[0]);
            tx.write_all(&hello).await?;
        }
        if self.role == Role::Viewer
            && let Err(error) = rx.read_exact(&mut hello).await
        {
            if let Some(quinn::ConnectionError::ApplicationClosed(end)) = conn.close_reason() {
                match end.error_code.into_inner() {
                    4 => anyhow::bail!(AccessError::Busy),
                    6 => anyhow::bail!(AccessError::Ended),
                    _ => (),
                }
            }
            return Err(error.into());
        }
        if self.role != Role::Viewer {
            if hello[0] == b'R' && self.mode == Mode::Desktop {
                conn.close(6u32.into(), b"fin");
                anyhow::bail!(AccessError::Ended);
            }
            let extended = hello[0] == b'3' && self.mode == Mode::Desktop;
            if extended {
                hello[0] = protocol::HELLO[0];
            }
            ensure!(hello == protocol::HELLO, "perfil incompatible");
            tx.write_all(&hello).await?;
            if extended {
                tx.write_all(&[0; 8]).await?;
            }
        }
        ensure!(hello == protocol::HELLO, "perfil incompatible");
        Ok((Channels { conn, tx, rx }, peer))
    }

    pub async fn pair<F, Fut>(self, approve: F) -> Result<()>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<bool>>,
    {
        let name = self.role.default_name();
        self.pair_named(name, approve).await
    }

    pub async fn pair_named<F, Fut>(mut self, name: &str, approve: F) -> Result<()>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<bool>>,
    {
        ensure!(self.mode != Mode::Desktop, "alta desactivada");
        self.installation.check_pairing(self.role, name, None)?;
        timeout(Duration::from_secs(120), async {
            let (mut link, peer) = self.handshake().await?;
            self.installation
                .check_pairing(self.role, name, Some(&peer))?;
            let display = if self.mode == Mode::MobilePair {
                link.compare(self.role, &self.installation.identity.fingerprint(), &peer)
                    .await?
            } else {
                peer.clone()
            };
            let confirmed = tokio::select! {
                result = approve(display) => result?,
                e = link.conn.closed() => return Err(e.into()),
            };
            ensure!(confirmed, "alta rechazada");
            link.tx.write_all(b"OK").await?;
            let mut answer = [0; 2];
            link.rx.read_exact(&mut answer).await?;
            ensure!(&answer == b"OK", "el otro equipo no aprobó");
            // Esperar confirmación de aplicación. Si ambos esperasen el ACK
            // del FIN, un cierre QUIC podría adelantarse al último ACK.
            match self.role {
                Role::Viewer => {
                    link.tx.write_all(b"LISTO").await?;
                    let result = link.conn.closed().await;
                    ensure!(
                        matches!(result, quinn::ConnectionError::ApplicationClosed(ref end)
                        if end.error_code == 2u32.into() && end.reason.as_ref() == b"alta"),
                        "el equipo no confirmó el alta: {result}"
                    );
                    self.installation.approve_named(self.role, &peer, name)
                }
                Role::Host | Role::MobileHost => {
                    let mut ready = [0; 5];
                    link.rx.read_exact(&mut ready).await?;
                    ensure!(&ready == b"LISTO", "alta interrumpida");
                    #[cfg(target_os = "linux")]
                    if let Some(tx) = self.saving.take() {
                        let _ = tx.send(());
                    }
                    self.installation.approve_named(self.role, &peer, name)?;
                    link.conn.close(2u32.into(), b"alta");
                    Ok(())
                }
            }
        })
        .await
        .context("el alta caducó")??;
        self.endpoint.wait_idle().await;
        Ok(())
    }

    pub async fn start(mut self) -> Result<Link<'a>> {
        ensure!(
            self.mode == Mode::Desktop,
            "el alta no permite acceder al escritorio"
        );
        let (link, peer) = timeout(Duration::from_secs(60), self.handshake()).await??;
        ensure!(
            self.installation
                .peers(self.role)?
                .iter()
                .any(|p| p.pin == peer),
            AccessError::Revoked
        );
        Ok(Link {
            endpoint: Some(self.endpoint),
            pin: peer,
            installation: self.installation,
            role: self.role,
            conn: link.conn,
            tx: link.tx,
            rx: link.rx,
        })
    }
}

fn authenticated(conn: &Connection, own: String) -> Result<String> {
    let chain = conn
        .peer_identity()
        .context("sin certificado")?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()
        .context("identidad inválida")?;
    let peer = fingerprint(chain.first().context("certificado ausente")?);
    ensure!(peer != own, "conexión a la propia instalación");
    ensure!(
        conn.max_datagram_size()
            .is_some_and(|n| n >= protocol::INPUT_LEN + 16),
        "sin datagramas"
    );
    Ok(peer)
}

struct Channels {
    conn: Connection,
    tx: SendStream,
    rx: RecvStream,
}

impl Channels {
    // Una sola revelación por apertura. Los dos extremos fijan su azar
    // antes de conocer el del otro. El exportador vincula cada compromiso
    // a este canal TLS y a las dos identidades en el mismo orden.
    async fn compare(&mut self, role: Role, own: &str, peer: &str) -> Result<String> {
        let host = role == Role::MobileHost;
        let keys = if host { [own, peer] } else { [peer, own] }.concat();
        self.compare_bound(host, b"EXPORTER-Vano-Mobile-SAS-1", keys.as_bytes(), || {})
            .await
    }

    async fn compare_bound(
        &mut self,
        host: bool,
        label: &[u8],
        context: &[u8],
        before_reveal: impl FnOnce(),
    ) -> Result<String> {
        use ring::{
            digest::{Context, SHA256},
            rand::{SecureRandom, SystemRandom},
        };
        let mut binding = [0; 32];
        self.conn
            .export_keying_material(&mut binding, label, context)
            .map_err(|_| anyhow::anyhow!("falló la vinculación TLS"))?;
        let hash = |tag: u8, data: &[u8]| {
            let mut ctx = Context::new(&SHA256);
            ctx.update(&[tag]);
            ctx.update(&binding);
            ctx.update(data);
            ctx.finish()
        };
        let mut nonce = [0; 32];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("sin azar seguro"))?;
        self.tx.write_all(hash(host as u8, &nonce).as_ref()).await?;
        let mut commitment = [0; 32];
        self.rx.read_exact(&mut commitment).await?;
        // Consumir el intento antes de escribir. El plazo puede vencer
        // incluso cuando el envío del nonce ya empezó.
        before_reveal();
        self.tx.write_all(&nonce).await?;
        let mut remote = [0; 32];
        self.rx.read_exact(&mut remote).await?;
        ensure!(
            hash((!host) as u8, &remote).as_ref() == commitment,
            "compromiso inválido"
        );
        let values = if host {
            [nonce, remote]
        } else {
            [remote, nonce]
        };
        let digest = hash(2, values.as_flattened());
        let code = u64::from_be_bytes(digest.as_ref()[..8].try_into()?) % 100_000_000;
        Ok(format!("{:04} {:04}", code / 10000, code % 10000))
    }
}

pub struct Link<'a> {
    endpoint: Option<Endpoint>,
    pin: String,
    installation: &'a Installation,
    role: Role,
    pub conn: Connection,
    pub tx: SendStream,
    pub rx: RecvStream,
}

impl Drop for Link<'_> {
    fn drop(&mut self) {
        self.close()
    }
}

impl Link<'_> {
    pub fn is_wan(&self) -> bool {
        local(self.conn.remote_address()).is_err()
    }

    pub fn installation(&self) -> &Installation {
        self.installation
    }
    pub fn close(&self) {
        self.conn.close(0u32.into(), b"fin")
    }
    pub async fn finish(self, success: bool) {
        if success {
            self.close();
        } else {
            self.conn.close(3u32.into(), b"error");
        }
        if let Some(ep) = &self.endpoint {
            ep.wait_idle().await;
        }
    }
    pub async fn revoke(self) -> Result<()> {
        self.conn.close(1u32.into(), b"revocado");
        let result = self
            .installation
            .peers(self.role)
            .and_then(|peers| {
                peers
                    .into_iter()
                    .find(|p| p.pin == self.pin)
                    .context(AccessError::Revoked)
            })
            .and_then(|p| self.installation.revoke_named(self.role, &p.name));
        if let Some(ep) = &self.endpoint {
            ep.wait_idle().await;
        }
        result
    }
}

#[test]
fn direct_lan_only() {
    let network = if_addrs::Ifv4Addr {
        ip: Ipv4Addr::new(192, 168, 6, 201),
        netmask: Ipv4Addr::new(255, 255, 252, 0),
        prefixlen: 22,
        broadcast: Some(Ipv4Addr::new(192, 168, 7, 255)),
    };
    let host = Ipv4Addr::new(192, 168, 4, 27);
    assert!(eligible(&network, true, host, Role::Viewer));
    assert!(eligible(&network, true, network.ip, Role::Host));
    assert!(!eligible(&network, true, host, Role::Host));
    assert!(!eligible(&network, false, host, Role::Viewer));
    assert!(!eligible(
        &network,
        true,
        network.broadcast.unwrap(),
        Role::Viewer
    ));
    let outside = Ipv4Addr::new(192, 168, 8, 1);
    assert!(!eligible(&network, true, outside, Role::Viewer));
    assert!(!same_subnet(outside, host, network.netmask.into()));
    assert!(!same_subnet(host, host, 0));
}

#[test]
fn mobile_pairing_admits_only_lan_neighbours() {
    let own = Ipv4Addr::new(192, 168, 6, 201);
    let mask = u32::from(Ipv4Addr::new(255, 255, 252, 0));
    let cases = [
        (Ipv4Addr::new(192, 168, 4, 27), true),   // vecino de la LAN
        (Ipv4Addr::new(181, 43, 10, 9), false),   // origen público
        (Ipv4Addr::new(192, 168, 8, 1), false),   // otra subred
        (Ipv4Addr::new(100, 81, 150, 72), false), // Tailscale, 100.64/10
        (own, false),                             // dirección propia
        (Ipv4Addr::new(192, 168, 4, 0), false),   // red
        (Ipv4Addr::new(192, 168, 7, 255), false), // difusión
    ];
    for (src, ok) in cases {
        assert_eq!(admitted(src, own, mask, true), ok, "{src}");
    }
    // Aunque la interfaz tuviera una IP pública, un vecino público no entra.
    let public = Ipv4Addr::new(203, 0, 113, 5);
    let mask24 = u32::from(Ipv4Addr::new(255, 255, 255, 0));
    assert!(!admitted(
        Ipv4Addr::new(203, 0, 113, 9),
        public,
        mask24,
        true
    ));
    // El alta de escritorio conserva la regla anterior de misma subred.
    assert!(admitted(own, own, mask, false));
    assert!(!admitted(Ipv4Addr::new(192, 168, 8, 1), own, mask, false));
    // Las pruebas en loopback no aplican el filtro de vecinos.
    let lo = Ipv4Addr::LOCALHOST;
    assert!(admitted(
        lo,
        lo,
        u32::from(Ipv4Addr::new(255, 0, 0, 0)),
        true
    ));
}

#[tokio::test]
async fn mobile_pair_checks_the_commitment_before_displaying_a_code() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut tower = Installation::open(&tmp.path().join("tower"))?;
    let mut phone = Installation::open(&tmp.path().join("phone"))?;
    let mut host = Pending::new(
        &mut tower,
        Role::MobileHost,
        Mode::MobilePair,
        "127.0.0.1:0".parse()?,
    )?;
    let mut viewer = Pending::new(
        &mut phone,
        Role::Viewer,
        Mode::MobilePair,
        host.local_addr()?,
    )?;
    timeout(Duration::from_secs(5), async {
        let ((mut s, peer), (mut c, own)) = tokio::try_join!(host.handshake(), viewer.handshake())?;
        c.tx.write_all(&[0; 64]).await?;
        assert_eq!(
            s.compare(Role::MobileHost, &own, &peer)
                .await
                .unwrap_err()
                .to_string(),
            "compromiso inválido"
        );
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
