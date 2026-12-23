use super::{Link, Mode, Pending, Trust, local, socket, tls};
use anyhow::{Context, Result, bail, ensure};
use quinn::Endpoint;
use session::{AccessError, Installation, Role};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Lan,
    Public,
    Discover,
}

pub(super) fn overlay(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if v.to_bits() >> 22 == 0x191)
}

pub(super) fn public(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a != 0
        && a < 224
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !overlay(ip.into())
        && !matches!((a, b, c), (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routes {
    pub lan: SocketAddr,
    pub public: Option<Ipv4Addr>,
    pub discovery: Option<Ipv4Addr>,
}

impl Routes {
    pub fn load(app: &Installation) -> Result<Option<Self>> {
        Ok(Self::read(app)?.map(|(routes, _)| routes))
    }

    /// El marcado real intenta además la última IP verificada y el redescubrimiento.
    pub fn for_probe(app: &Installation) -> Result<Option<(Self, bool)>> {
        Ok(Self::read(app)?.map(|(r, verified)| {
            (
                r,
                r.discovery.is_some() || verified.is_some_and(|ip| Some(ip) != r.public),
            )
        }))
    }

    // El IGD puede cambiar antes de que funcione el reenvío. Conservar
    // también la última salida que el cliente verificó contra su torre.
    fn read(app: &Installation) -> Result<Option<(Self, Option<Ipv4Addr>)>> {
        let Some(bytes) = app.route_data()? else {
            return Ok(None);
        };
        ensure!(bytes.len() == 18, "rutas incompletas");
        let verified = Ipv4Addr::from(<[u8; 4]>::try_from(&bytes[14..])?);
        ensure!(
            verified.is_unspecified() || public(verified),
            "respaldo inválido"
        );
        let (address, ips) = bytes[..14].split_at(6);
        let lan = SocketAddr::from((
            [address[0], address[1], address[2], address[3]],
            u16::from_be_bytes([address[4], address[5]]),
        ));
        let mut routes = Self {
            lan,
            public: None,
            discovery: None,
        };
        routes.learn(ips.try_into()?)?;
        Ok(Some((
            routes,
            (!verified.is_unspecified()).then_some(verified),
        )))
    }

    fn validate(&self) -> Result<()> {
        local(self.lan)?;
        ensure!(
            self.lan.port() != 0
                && self.public.is_none_or(public)
                && self.discovery.is_none_or(|ip| overlay(ip.into())),
            "rutas inválidas"
        );
        Ok(())
    }

    fn learn(&mut self, ips: [u8; 8]) -> Result<()> {
        let [a, b, c, d, e, f, g, h] = ips;
        let outside = Ipv4Addr::new(a, b, c, d);
        let tail = Ipv4Addr::new(e, f, g, h);
        if !outside.is_unspecified() {
            self.public = Some(outside);
        }
        if !tail.is_unspecified() {
            self.discovery = Some(tail);
        }
        self.validate()
    }

    pub fn save(&self, app: &Installation) -> Result<()> {
        self.store(app, None)
    }

    /// Editar solo la LAN sin borrar lo aprendido durante conexiones verificadas.
    pub fn save_lan(app: &Installation, lan: SocketAddr) -> Result<()> {
        let (mut routes, verified) = Self::read(app)?.unwrap_or((
            Self {
                lan,
                public: None,
                discovery: None,
            },
            None,
        ));
        routes.lan = lan;
        routes.store(app, verified)
    }

    fn store(&self, app: &Installation, verified: Option<Ipv4Addr>) -> Result<()> {
        self.validate()?;
        let IpAddr::V4(addr) = self.lan.ip() else {
            bail!("se requiere IPv4")
        };
        let mut data = addr.octets().to_vec();
        data.extend(self.lan.port().to_be_bytes());
        data.extend(self.public.unwrap_or(Ipv4Addr::UNSPECIFIED).octets());
        data.extend(self.discovery.unwrap_or(Ipv4Addr::UNSPECIFIED).octets());
        data.extend(verified.unwrap_or(Ipv4Addr::UNSPECIFIED).octets());
        app.save_route_data(&data)
    }
}

#[cfg(not(target_os = "android"))]
fn direct(udp: &UdpSocket, addr: SocketAddr, route: Route) -> Result<()> {
    use socket2::SockRef;
    if route == Route::Discover {
        SockRef::from(udp).bind_device(Some(b"tailscale0"))?;
    } else if route == Route::Public {
        let output = std::process::Command::new("ip")
            .args(["-4", "route", "get", &addr.ip().to_string()])
            .output()?;
        let text = std::str::from_utf8(&output.stdout)?;
        let words: Vec<_> = text.split_whitespace().collect();
        let dev = words
            .windows(2)
            .find(|p| p[0] == "dev")
            .context(AccessError::NoRoute)?[1];
        ensure!(
            output.status.success() && words.contains(&"via") && super::physical(dev),
            AccessError::Vpn
        );
        SockRef::from(udp).bind_device(Some(dev.as_bytes()))?;
    }
    Ok(())
}

pub(super) fn route_socket(
    addr: SocketAddr,
    route: Route,
    bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>,
) -> Result<UdpSocket> {
    let udp = match route {
        Route::Lan => socket(addr, Role::Viewer)?.0,
        _ => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?,
    };
    #[cfg(not(target_os = "android"))]
    direct(&udp, addr, route)?;
    bind(&udp, addr, route)?;
    Ok(udp)
}

/// Instantánea para consultar el servicio sin retener el bloqueo de los
/// vínculos mientras se espera la red. No abre escritorio ni aprende rutas.
pub struct Probe {
    config: quinn::ClientConfig,
    routes: Routes,
}

impl Probe {
    pub fn new(app: &Installation) -> Result<Self> {
        let routes = Routes::load(app)?.context("sin dirección guardada")?;
        let pin = app.peer(Role::Viewer)?.context("sin vínculo")?;
        let config = tls::client(
            &app.identity,
            Trust::Pinned {
                pins: vec![pin],
                routes: true,
                // P no abre vídeo. El servicio de destino elige /4, /3 o /2.
                fec: true,
            },
            true,
        )?;
        Ok(Self { config, routes })
    }

    pub async fn available(
        self,
        bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>,
    ) -> Result<bool> {
        let lan = self.routes.lan;
        let public = self
            .routes
            .public
            .map(|ip| SocketAddr::new(ip.into(), lan.port()));
        for (addr, kind) in [(Some(lan), Route::Lan), (public, Route::Public)] {
            let Some(addr) = addr else { continue };
            let socket = match route_socket(addr, kind, &bind) {
                Ok(socket) => socket,
                Err(e) if AccessError::of(&e) == Some(AccessError::Vpn) => return Err(e),
                Err(_) => continue,
            };
            let endpoint = Endpoint::new(
                Default::default(),
                None,
                socket,
                Arc::new(quinn::TokioRuntime),
            )?;
            let attempt = async {
                let conn = endpoint
                    .connect_with(self.config.clone(), addr, "vano.local")?
                    .await?;
                let (mut tx, _rx) = conn.open_bi().await?;
                let mut hello = protocol::HELLO.to_vec();
                hello[0] = b'P';
                tx.write_all(&hello).await?;
                Ok::<_, anyhow::Error>(conn.closed().await)
            };
            if let Ok(Ok(quinn::ConnectionError::ApplicationClosed(end))) =
                timeout(Duration::from_millis(1500), attempt).await
                && end.reason.as_ref() == b"estado"
            {
                return Ok(end.error_code == 7u32.into());
            }
        }
        bail!("sin respuesta")
    }
}

pub async fn connect(
    app: &Installation,
    lan: SocketAddr,
    resume: bool,
    bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>,
) -> Result<Link<'_>> {
    dial(app, lan, if resume { b'R' } else { b'3' }, bind).await
}

/// Consulta independiente. Nunca envía un saludo de escritorio ni despierta al equipo.
#[cfg(target_os = "linux")]
pub async fn connect_update(app: &Installation) -> Result<Link<'_>> {
    let lan = Routes::load(app)?.context("sin dirección guardada")?.lan;
    dial(app, lan, b'U', |_, _, _| Ok(())).await
}

async fn dial(
    app: &Installation,
    lan: SocketAddr,
    purpose: u8,
    bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>,
) -> Result<Link<'_>> {
    let (mut routes, mut verified) = Routes::read(app)?.unwrap_or((
        Routes {
            lan,
            public: None,
            discovery: None,
        },
        None,
    ));
    routes.lan = lan;
    routes.validate()?;
    let pin = app.peer(Role::Viewer)?.context(AccessError::Unpaired)?;
    let mut failure = anyhow::anyhow!(AccessError::NoRoute);
    if purpose == b'U' {
        routes.public = verified;
        routes.discovery = None;
    }
    let backup = verified.filter(|ip| Some(*ip) != routes.public);
    for (route, fallback) in [
        (Route::Lan, false),
        (Route::Public, false),
        (Route::Public, true),
        (Route::Discover, false),
        (Route::Public, false),
    ] {
        let addr = match route {
            Route::Lan => lan,
            Route::Public => {
                let Some(ip) = (if fallback { backup } else { routes.public }) else {
                    continue;
                };
                SocketAddr::new(ip.into(), lan.port())
            }
            Route::Discover => {
                let Some(ip) = routes.discovery else {
                    break;
                };
                SocketAddr::new(ip.into(), lan.port())
            }
        };
        let attempt = async {
            let udp = route_socket(addr, route, &bind)?;
            let mut endpoint =
                Endpoint::new(Default::default(), None, udp, Arc::new(quinn::TokioRuntime))?;
            endpoint.set_default_client_config(tls::client(
                &app.identity,
                Trust::Pinned {
                    pins: vec![pin.clone()],
                    routes: true,
                    fec: route == Route::Public,
                },
                cfg!(target_os = "android"),
            )?);
            let mut pending = Pending {
                installation: app,
                role: Role::Viewer,
                mode: Mode::Desktop,
                endpoint,
                address: addr,
                mask: 0,
                #[cfg(target_os = "linux")]
                saving: None,
            };
            let ms = if route == Route::Lan { 1250 } else { 3200 };
            let kind = match route {
                Route::Discover => b'?',
                _ => purpose,
            };
            let (mut link, peer) =
                timeout(Duration::from_millis(ms), pending.exchange(Some(kind))).await??;
            ensure!(
                peer == pin && app.peer(Role::Viewer)?.as_ref() == Some(&peer),
                AccessError::Revoked
            );
            let finish = |link: super::Channels| {
                eprintln!("Ruta directa: {route:?}");
                Ok(Some(Link {
                    endpoint: Some(pending.endpoint),
                    installation: app,
                    role: Role::Viewer,
                    pin: peer,
                    conn: link.conn,
                    tx: link.tx,
                    rx: link.rx,
                }))
            };
            if kind == b'U' {
                return finish(link);
            }
            let mut ips = [0u8; 18];
            let count = if route == Route::Discover {
                4
            } else if tls::wake_negotiated(&link.conn) {
                18
            } else {
                8
            };
            timeout(
                Duration::from_secs(6),
                link.rx.read_exact(&mut ips[..count]),
            )
            .await??;
            if route == Route::Discover {
                ensure!(ips[..4] != [0; 4], AccessError::NoRoute);
            }
            routes.learn(ips[..8].try_into()?)?;
            if route == Route::Public
                && let IpAddr::V4(ip) = addr.ip()
            {
                routes.public = Some(ip);
                verified = Some(ip);
            }
            if route == Route::Discover {
                link.conn.close(0u32.into(), b"consulta");
                return Ok::<_, anyhow::Error>(None);
            }
            let saved = routes.store(app, verified).and_then(|()| {
                if count == 18 {
                    super::wake::remember(app, lan, &ips[8..])?;
                }
                Ok(())
            });
            if let Err(error) = saved {
                eprintln!("No se pudieron guardar las rutas: {error:#}");
            }
            if route == Route::Public {
                link.conn.set_max_concurrent_uni_streams(5u32.into());
            }
            finish(link)
        }
        .await;
        match attempt {
            Ok(Some(link)) => return Ok(link),
            Ok(None) => {
                eprintln!("Dirección pública actualizada");
            }
            Err(e)
                if matches!(
                    AccessError::of(&e),
                    Some(AccessError::Busy | AccessError::Revoked | AccessError::Ended)
                ) =>
            {
                return Err(e);
            }
            Err(e) => {
                if route != Route::Discover {
                    failure = if AccessError::of(&e) == Some(AccessError::Vpn)
                        // El adaptador JNI anterior solo identifica la VPN por su mensaje.
                        || cfg!(target_os = "android") && e.to_string() == "VPN"
                        || matches!(
                            e.downcast_ref::<quinn::ConnectionError>(),
                            Some(
                                quinn::ConnectionError::TransportError(_)
                                    | quinn::ConnectionError::ApplicationClosed(_)
                            )
                        ) {
                        e
                    } else {
                        anyhow::anyhow!(AccessError::NoRoute)
                    };
                }
                if route == Route::Discover {
                    break;
                }
            }
        }
    }
    Err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_route_handshakes_leave_the_stream_aligned() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Installation::open(&dir.path().join("host"))?;
        let mut viewer = Installation::open(&dir.path().join("viewer"))?;
        host.approve(Role::Host, &viewer.identity.fingerprint())?;
        viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
        let addr = "127.0.0.1:0".parse()?;
        timeout(Duration::from_secs(5), async {
            // Pending ofrece únicamente /2. Simular primero un emisor antiguo.
            let old = Pending::new(&mut host, Role::Host, Mode::Desktop, addr)?;
            let client = connect(&viewer, old.local_addr()?, false, |_, _, _| Ok(()));
            let (mut server, mut client) = tokio::try_join!(old.start(), client)?;
            server.tx.write_all(b"X").await?;
            let mut marker = [0];
            client.rx.read_exact(&mut marker).await?;
            assert_eq!(&marker, b"X");
            assert!(viewer.wake_data()?.is_none());
            drop((server, client));

            // Un visor antiguo lee exactamente ocho bytes antes del perfil.
            let mut server = crate::Service::listen(&host, addr)?;
            let mut old = Pending::new(
                &mut viewer,
                Role::Viewer,
                Mode::Desktop,
                server.local_addr()?,
            )?;
            let ((_, mut server), (mut client, _)) =
                tokio::try_join!(server.accept(false), old.exchange(Some(b'3')))?;
            server.tx.write_all(b"Y").await?;
            let mut bytes = [0; 9];
            client.rx.read_exact(&mut bytes).await?;
            assert_eq!(&bytes, b"\0\0\0\0\0\0\0\0Y");
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[test]
    fn reserved_addresses_are_not_public() {
        for ip in [
            "127.0.0.1",
            "192.168.4.27",
            "0.1.2.3",
            "100.64.0.0",
            "100.127.255.255",
            "169.254.1.2",
            "198.19.0.1",
            "198.51.100.1",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        assert!(public("94.26.61.21".parse().unwrap()));
    }
}
