use super::{Channels, Link, Trust, authenticated, routes::overlay, tls};
use anyhow::{Context, Result, ensure};
use quinn::Endpoint;
use session::{Installation, Peer};
use std::sync::{Arc, Weak};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::JoinSet, time::timeout};

type Accepted = (Channels, String, u8, [u8; 10]);

type Update = for<'s> fn(
    &'s mut quinn::SendStream,
    &'s mut quinn::RecvStream,
) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 's>>;

pub struct Service<'a> {
    update: Option<Update>,
    permissions: Permissions<'a>,
    app: &'a Installation,
    session: Option<std::fs::File>,
    endpoint: Endpoint,
    wan: Option<Arc<quinn::ServerConfig>>,
    pending: JoinSet<Result<Accepted>>,
    public: tokio::sync::watch::Receiver<Ipv4Addr>,
    refresh: Arc<tokio::sync::Notify>,
    attempts: Attempts,
    last_warning: Option<Instant>,
}

/// LAN, WAN y los saludos ya iniciados consultan la misma lista. Se puede
/// recargar sin cancelar accept ni la reserva que viene de SDDM.
#[derive(Clone)]
pub struct Permissions<'a> {
    app: &'a Installation,
    devices: watch::Sender<Vec<Peer>>,
}

impl Permissions<'_> {
    pub fn reload(&self) -> Result<()> {
        let devices = self.app.devices().inspect_err(|_| {
            self.devices.send_replace(Vec::new());
        })?;
        self.devices.send_replace(devices);
        Ok(())
    }

    pub fn allows(&self, peer: &Peer) -> bool {
        self.devices
            .borrow()
            .iter()
            .any(|p| p.pin == peer.pin && p.role == peer.role)
    }
}

async fn revoked(mut devices: watch::Receiver<Vec<Peer>>, peer: &Peer) {
    let _ = devices
        .wait_for(|peers| {
            !peers
                .iter()
                .any(|p| p.pin == peer.pin && p.role == peer.role)
        })
        .await;
}

// Solo se contabilizan orígenes que ya respondieron al Retry. Cada intento
// ocupa un hueco hasta que termina su tarea, incluso al cambiar de segundo.
#[derive(Default)]
struct Attempts(Vec<(IpAddr, Instant, Weak<()>)>);

impl Attempts {
    fn admit(&mut self, ip: IpAddr, now: Instant) -> Option<Arc<()>> {
        self.0.retain(|(_, t, task)| {
            now.duration_since(*t) < Duration::from_secs(1) || task.strong_count() != 0
        });
        let mut same = 0;
        let mut pending = 0;
        for (addr, _, task) in &self.0 {
            if *addr == ip {
                same += 1;
                pending += usize::from(task.strong_count() != 0);
            }
        }
        if same >= 8 || pending >= 2 || self.0.len() >= 64 {
            return None;
        }
        let permit = Arc::new(());
        self.0.push((ip, now, Arc::downgrade(&permit)));
        Some(permit)
    }
}

#[cfg(target_os = "linux")]
async fn route(args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new("ip");
    let output = timeout(
        Duration::from_secs(1),
        cmd.args(["-4", "route"])
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())?
}

#[cfg(target_os = "linux")]
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut words = line.split_whitespace();
    words.find(|word| *word == key)?;
    words.next()
}

// La IP de destino y el camino de vuelta deben corresponder a la
// interfaz esperada. Quinn no permite migrar la conexión tras el saludo.
#[cfg(target_os = "linux")]
async fn allowed(src: IpAddr, dst: IpAddr) -> Option<[u8; 10]> {
    if src.is_loopback() && dst.is_loopback() {
        return Some([0; 10]);
    }
    let path = route(&["get", &src.to_string(), "from", &dst.to_string()]).await?;
    let dev = field(&path, "dev")?;
    if !interface(src, dst, dev, super::physical(dev)) {
        return None;
    }
    let nic = if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|i| i.name == dev && i.ip() == dst)?;
    // Una interfaz sin datos de encendido sigue admitiendo sesiones.
    Some(wake_address(&nic).unwrap_or_default())
}

#[cfg(target_os = "linux")]
fn wake_address(nic: &if_addrs::Interface) -> Option<[u8; 10]> {
    let if_addrs::IfAddr::V4(addr) = &nic.addr else {
        return None;
    };
    if !addr.ip.is_private() {
        return None;
    }
    let text = std::fs::read_to_string(format!("/sys/class/net/{}/address", nic.name)).ok()?;
    let mut bytes = [0; 10];
    let mut parts = text.trim().split(':');
    for octet in &mut bytes[..6] {
        *octet = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    bytes[6..].copy_from_slice(&addr.broadcast?.octets());
    Some(bytes)
}

#[cfg(target_os = "linux")]
fn interface(src: IpAddr, dst: IpAddr, dev: &str, physical: bool) -> bool {
    if overlay(src) {
        dev == "tailscale0" && overlay(dst)
    } else {
        physical && dev != "tailscale0" && !overlay(dst)
    }
}

fn hello_allowed(tail: bool, kind: u8) -> bool {
    if tail {
        kind == b'?'
    } else {
        matches!(kind, b'3' | b'R' | b'U' | b'P') || kind == protocol::HELLO[0]
    }
}

// Solo consulta el IGD local. No se crean ni se renuevan reenvíos.
#[cfg(target_os = "linux")]
async fn external() -> Option<Ipv4Addr> {
    let routes = route(&["show", "default"]).await?;
    let path = routes.lines().next()?;
    let gateway: Ipv4Addr = field(path, "via")?.parse().ok()?;
    let dev = field(path, "dev")?;
    if !gateway.is_private() || !super::physical(dev) {
        return None;
    }
    let mut cmd = tokio::process::Command::new("upnpc");
    let output = timeout(
        Duration::from_secs(5),
        cmd.args(["-m", dev, "-s"]).kill_on_drop(true).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    igd_address(std::str::from_utf8(&output.stdout).ok()?, gateway)
}

#[cfg(target_os = "linux")]
fn igd_address(text: &str, gateway: Ipv4Addr) -> Option<Ipv4Addr> {
    let url = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("Found valid IGD : http://"))?;
    let host = url.split([':', '/']).next()?;
    if host.parse::<Ipv4Addr>().ok()? != gateway {
        return None;
    }
    text.lines()
        .find_map(|l| {
            let (key, value) = l.split_once('=')?;
            (key.trim() == "ExternalIPAddress")
                .then(|| value.trim().parse().ok())
                .flatten()
        })
        .filter(|ip| super::routes::public(*ip))
}

fn discovery_ip() -> Ipv4Addr {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .find_map(|i| match i.ip() {
            IpAddr::V4(ip) if i.name == "tailscale0" && overlay(ip.into()) => Some(ip),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::UNSPECIFIED)
}

impl<'a> Service<'a> {
    pub fn listen(app: &'a Installation, addr: SocketAddr) -> Result<Self> {
        Self::open(app, addr, false)
    }

    /// El escritorio dispone de un codificador al que pedir una IDR.
    /// El puente de inicio de sesión conserva los flujos fiables.
    pub fn desktop(app: &'a Installation, addr: SocketAddr) -> Result<Self> {
        // La vuelta a CUBIC también restaura los flujos fiables. Con la
        // ventana reducida por pérdidas, añadir paridad empeora las pausas.
        let fec = std::env::var("VANO_CONGESTION").as_deref() != Ok("cubic");
        Self::open(app, addr, fec)
    }

    fn open(app: &'a Installation, addr: SocketAddr, fec: bool) -> Result<Self> {
        ensure!(addr.is_ipv4(), "se requiere IPv4");
        let devices = watch::Sender::new(app.devices()?);
        let server = |fec| {
            tls::server(
                &app.identity,
                Trust::Service {
                    devices: devices.subscribe(),
                    fec,
                },
                true,
            )
        };
        // Instalar el controlador adaptable solo para el escritorio público.
        // La conexión arranca en CUBIC y solo /4 puede activar el cambio.
        let wan = if fec {
            let mut wan = server(true)?;
            let mut transport = super::limits(true);
            transport.congestion_controller_factory(Arc::new(super::video::congestion::Adaptive));
            wan.transport_config(Arc::new(transport));
            Some(Arc::new(wan))
        } else {
            None
        };
        let config = server(false)?;
        let (sender, public) = tokio::sync::watch::channel(Ipv4Addr::UNSPECIFIED);
        let refresh = Arc::new(tokio::sync::Notify::new());
        #[cfg(target_os = "linux")]
        if !addr.ip().is_loopback() {
            let refresh = refresh.clone();
            tokio::spawn(async move {
                loop {
                    let ip = tokio::select! {
                        _ = sender.closed() => return,
                        result = external() => result.unwrap_or(Ipv4Addr::UNSPECIFIED),
                    };
                    if ip.is_unspecified() {
                        eprintln!("Sin dirección pública del IGD");
                    }
                    if sender.send(ip).is_err() {
                        return;
                    }
                    tokio::select! {
                        _ = sender.closed() => return,
                        _ = refresh.notified() => (),
                        _ = tokio::time::sleep(Duration::from_secs(120)) => (),
                    }
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        drop(sender);
        Ok(Self {
            update: None,
            permissions: Permissions { app, devices },
            app,
            session: None,
            public,
            refresh,
            endpoint: Endpoint::server(config, addr)?,
            wan,
            pending: JoinSet::new(),
            attempts: Attempts::default(),
            last_warning: None,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.endpoint.local_addr()?)
    }

    pub fn permissions(&self) -> Permissions<'a> {
        self.permissions.clone()
    }

    pub fn offer_updates(&mut self, send: Update) {
        self.update = Some(send);
    }

    fn rejected(&mut self) {
        if self
            .last_warning
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            self.last_warning = Some(Instant::now());
            eprintln!("Vano descartó uno o más intentos de conexión");
        }
    }

    pub async fn accept(&mut self, busy: bool) -> Result<(Peer, Link<'a>)> {
        self.next(if busy { Some("") } else { None }).await
    }

    /// Tras cerrar la pantalla. Perder un enlace o reservar otro para el
    /// mismo visor no libera el escritorio para el sentido contrario.
    pub fn release(&mut self) {
        self.session = None;
    }

    // Solo el mismo certificado puede sustituir su enlace en recuperación.
    pub async fn next(&mut self, active: Option<&str>) -> Result<(Peer, Link<'a>)> {
        self.receive(active, false, None).await
    }

    pub async fn reserved(&mut self, pin: &str) -> Result<(Peer, Link<'a>)> {
        self.receive(Some(pin), true, None).await
    }

    /// La reserva se liberó por tiempo. Admitir también al último portátil
    /// si vuelve antes de la próxima sesión, sin bloquear a otros equipos.
    pub async fn after_timeout(&mut self, pin: &str) -> Result<(Peer, Link<'a>)> {
        self.receive(None, false, Some(pin)).await
    }

    async fn receive(
        &mut self,
        active: Option<&str>,
        reserved: bool,
        expired: Option<&str>,
    ) -> Result<(Peer, Link<'a>)> {
        // En el traspaso desde SDDM aún no hay sesión en este proceso.
        // La espera posee la reserva hasta entregarla al visor. Al cancelar
        // o vencer el plazo se libera con el futuro, sin tocar una sesión previa.
        let handoff = if reserved && self.session.is_none() {
            self.app.claim()?
        } else {
            None
        };
        loop {
            tokio::select! {
                biased;
                result = self.pending.join_next(), if !self.pending.is_empty() => {
                    let Some(Ok(Ok((mut link, pin, kind, wake)))) = result else {
                        self.rejected();
                        continue;
                    };
                    let Some(peer) = self.app.devices()?.into_iter().find(|p|p.pin == pin) else {
                        self.rejected();
                        continue;
                    };
                    if kind == b'P' {
                        // Solo estado. Nunca adquirir la sesión ni renovar una reserva.
                        let free = active.is_none() && self.session.is_none() && self.app.claim()?.is_some();
                        link.conn.close(if free { 7u32 } else { 4u32 }.into(), b"estado");
                        continue;
                    }
                    if kind == b'?' {
                        let devices = self.permissions.devices.subscribe();
                        let mut public = self.public.clone();
                        public.borrow_and_update();
                        self.refresh.notify_one();
                        self.pending.spawn(async move {
                            let query = async {
                                link.tx.write_all(protocol::HELLO).await?;
                                let _ = public.changed().await;
                                let ip = *public.borrow();
                                link.tx.write_all(&ip.octets()).await?;
                                link.tx.finish()?;
                                let _ = link.tx.stopped().await;
                                Ok::<_,anyhow::Error>(())
                            };
                            tokio::select! {
                                _ = revoked(devices, &peer) => link.conn.close(1u32.into(), b"revocado"),
                                result = timeout(Duration::from_secs(7), query) => result??,
                            }
                            Ok((link,pin,0,[0;10]))
                        });
                        continue;
                    }
                    if kind == 0 {continue;}
                    // Nunca devolver una consulta al bucle de escritorio, ni siquiera
                    // durante la reserva de este mismo certificado.
                    if kind == b'U' {
                        let Some(send) = self.update.filter(|_| active.is_none() && peer.role == session::Role::Host) else {
                            link.conn.close(4u32.into(), b"ocupado");
                            continue;
                        };
                        let Some(claim) = self.app.claim()? else {
                            link.conn.close(4u32.into(), b"ocupado");
                            continue;
                        };
                        let devices = self.permissions.devices.subscribe();
                        self.pending.spawn(async move {
                            let _claim = claim;
                            let transfer = timeout(Duration::from_secs(45), async {
                                link.tx.write_all(protocol::HELLO).await?;
                                send(&mut link.tx, &mut link.rx).await?;
                                link.tx.finish()?;
                                link.tx.stopped().await?;
                                Ok::<_,anyhow::Error>(())
                            });
                            tokio::select! {
                                _ = revoked(devices, &peer) => link.conn.close(1u32.into(), b"revocado"),
                                result = transfer => if let Err(e) = result.map_err(anyhow::Error::from).and_then(|r| r) {
                                    eprintln!("Actualización para {} interrumpida: {e:#}", peer.name);
                                }
                            }
                            Ok((link,pin,0,[0;10]))
                        });
                        continue;
                    }
                    // Tras «Cortar» o un cierre explícito no hay excepción.
                    if kind == b'R' && active.is_none() && expired != Some(pin.as_str()) {
                        link.conn.close(6u32.into(), b"fin");
                        continue;
                    }
                    if active.is_some_and(|p| p != pin || !(kind == b'R' || reserved && kind == b'3')) {
                        link.conn.close(4u32.into(), b"ocupado");
                        continue;
                    }
                    // Adquirir antes del saludo. Si el envío falla, soltar
                    // el bloqueo local sin afectar una reserva anterior.
                    let claim = if self.session.is_none() && handoff.is_none() {
                        let Some(file) = self.app.claim()? else {
                            link.conn.close(4u32.into(), b"ocupado");
                            continue;
                        };
                        Some(file)
                    } else {
                        None
                    };
                    if !matches!(timeout(Duration::from_secs(1),link.tx.write_all(protocol::HELLO)).await,Ok(Ok(()))) { continue; }
                    if kind != protocol::HELLO[0] {
                        // Una torre recién iniciada puede seguir buscando el IGD.
                        if !self.public.has_changed().unwrap_or(true) && self.public.borrow().is_unspecified() {
                            let _ = timeout(Duration::from_secs(5),self.public.clone().changed()).await;
                        }
                        let ip = *self.public.borrow();
                        let tail = if self.endpoint.local_addr()?.ip().is_loopback() {Ipv4Addr::UNSPECIFIED} else {discovery_ip()};
                        let mut addresses = [ip.octets(),tail.octets()].concat();
                        if tls::wake_negotiated(&link.conn) {
                            addresses.extend(wake);
                        }
                        if !matches!(timeout(Duration::from_secs(1),link.tx.write_all(&addresses)).await, Ok(Ok(()))){continue;}
                    }
                    // Recargar puede haber respondido mientras se esperaba al IGD.
                    if !self.permissions.allows(&peer) {
                        link.conn.close(1u32.into(), b"revocado");
                        continue;
                    }
                    if self.session.is_none() {
                        self.session = handoff.or(claim);
                    }
                    return Ok((peer.clone(), Link {
                        endpoint: None, installation: self.app, role: peer.role, pin,
                        conn: link.conn, tx: link.tx, rx: link.rx,
                    }));
                }
                incoming = self.endpoint.accept() => {
                    let attempt = incoming.context("escucha cerrada")?;
                    let ip = attempt.remote_address().ip();
                    let tail = overlay(ip);
                    if tail != attempt.local_ip().is_some_and(overlay) || self.pending.len() >= 64 {
                        attempt.ignore();
                        self.rejected();
                    } else if !attempt.remote_address_validated() {
                        let _ = attempt.retry();
                    } else if let Some(permit) = self.attempts.admit(ip, Instant::now()) {
                        let own = self.app.identity.fingerprint();
                        let wan = self.wan.clone().filter(|_| matches!(ip, IpAddr::V4(v) if super::routes::public(v)));
                        self.pending.spawn(async move {
                            let _permit = permit;
                            timeout(Duration::from_secs(5), async {
                                let conn = match wan {
                                    Some(config) => attempt.accept_with(config)?.await?,
                                    None => attempt.await?,
                                };
                                let pin = authenticated(&conn, own)?;
                                #[cfg(target_os = "linux")]
                                let wake = allowed(ip, conn.local_ip().context("sin interfaz")?).await.context("ruta incompatible")?;
                                #[cfg(not(target_os = "linux"))]
                                let wake = [0;10];
                                let (tx, mut rx) = conn.accept_bi().await?;
                                let mut hello = [0; protocol::HELLO.len()];
                                rx.read_exact(&mut hello).await?;
                                let kind = hello[0];
                                ensure!(hello_allowed(tail,kind), "ruta incompatible");
                                hello[0]=protocol::HELLO[0];
                                ensure!(hello == protocol::HELLO, "perfil incompatible");
                                Ok((Channels {conn, tx, rx}, pin,kind,wake))
                            }).await?
                        });
                    } else {
                        attempt.ignore();
                        self.rejected();
                    }
                }
            }
        }
    }
}

#[test]
fn retry_limits_are_per_validated_address_and_bounded() {
    for (ip, expected) in [
        ("100.63.255.255", false),
        ("100.64.0.0", true),
        ("100.127.255.255", true),
        ("100.128.0.0", false),
    ] {
        assert_eq!(overlay(ip.parse().unwrap()), expected);
    }
    let mut attempts = Attempts::default();
    let now = Instant::now();
    let a = "192.168.1.2".parse().unwrap();
    let b = "192.168.1.3".parse().unwrap();
    let first = attempts.admit(a, now).unwrap();
    let second = attempts.admit(a, now).unwrap();
    assert!(attempts.admit(a, now).is_none());
    assert!(attempts.admit(b, now).is_some());
    let later = now + Duration::from_secs(2);
    assert!(attempts.admit(a, later).is_none());
    drop((first, second));
    for _ in 0..8 {
        assert!(attempts.admit(a, later).is_some());
    }
    assert!(attempts.admit(a, later).is_none());
    assert!(attempts.admit(b, later).is_some());
    for n in 1..=55 {
        assert!(
            attempts
                .admit(std::net::Ipv4Addr::new(10, 0, 0, n).into(), later)
                .is_some()
        );
    }
    assert!(attempts.admit(b, later).is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn only_the_gateway_may_announce_a_public_ipv4() {
    let status =
        "Found valid IGD : http://192.168.4.1:5000/control\nExternalIPAddress = 94.26.61.21";
    let gateway = Ipv4Addr::new(192, 168, 4, 1);
    assert_eq!(
        igd_address(status, gateway),
        Some(Ipv4Addr::new(94, 26, 61, 21))
    );
    for bad in [
        status.replace("4.1:", "4.10:"),
        status.replace("94.26.", "100.64."),
        status.replace("94.26.", "192.168."),
    ] {
        assert!(igd_address(&bad, gateway).is_none());
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn late_resume_keeps_routes_aligned_on_v3_and_v4() -> Result<()> {
    use crate::{Mode, Pending, video};
    use session::Role;
    let dir = tempfile::tempdir()?;
    let host = Installation::open(&dir.path().join("host"))?;
    let mut viewer = Installation::open(&dir.path().join("viewer"))?;
    let pin = viewer.identity.fingerprint();
    host.approve(Role::Host, &pin)?;
    viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
    let mut server = Service::open(&host, "127.0.0.1:0".parse()?, true)?;
    server
        .endpoint
        .set_server_config(server.wan.take().map(Arc::unwrap_or_clone));
    let addr = server.local_addr()?;
    timeout(Duration::from_secs(5), async {
        for fec in [false, true] {
            let config = tls::client(
                &viewer.identity,
                Trust::Pinned {
                    pins: vec![host.identity.fingerprint()],
                    routes: true,
                    fec,
                },
                false,
            )?;
            let mut client = Pending::new(&mut viewer, Role::Viewer, Mode::Desktop, addr)?;
            client.endpoint.set_default_client_config(config);
            let ((peer, mut tower), (mut laptop, _)) =
                tokio::try_join!(server.after_timeout(&pin), client.exchange(Some(b'R')))?;
            assert_eq!(peer.pin, pin);
            assert!(tls::wake_negotiated(&laptop.conn));
            assert_eq!(tls::fec_negotiated(&laptop.conn), fec);
            tower.tx.write_all(b"panel").await?;
            let mut prefix = [0; 23];
            laptop.rx.read_exact(&mut prefix).await?;
            assert_eq!(prefix[..18], [0; 18]);
            assert_eq!(&prefix[18..], b"panel");
            let sender = video::Sender::open(&tower.conn, Arc::default()).await?;
            let (stream, _) = video::incoming(&laptop.conn).await?;
            assert_eq!((sender.is_some(), stream.is_some()), (fec, fec));
            server.release();
        }
        Ok(())
    })
    .await?
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn update_query_on_v4_has_no_desktop_preamble() -> Result<()> {
    use session::Role;
    const VERSION: &[u8; 61] = b"00000000000000000001 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let dir = tempfile::tempdir()?;
    let host = Installation::open(&dir.path().join("host"))?;
    let mut viewer = Installation::open(&dir.path().join("viewer"))?;
    host.approve(Role::Host, &viewer.identity.fingerprint())?;
    viewer.approve(Role::Viewer, &host.identity.fingerprint())?;
    // Usar las dos configuraciones de WAN en loopback, sin una ruta pública.
    let mut server = Service::open(&host, "127.0.0.1:0".parse()?, true)?;
    server
        .endpoint
        .set_server_config(server.wan.take().map(Arc::unwrap_or_clone));
    // Una consulta de disponibilidad al mismo servicio WAN debe dejarlo
    // libre para U y cerrarse sin esperar el preámbulo de vídeo.
    crate::Routes {
        lan: server.local_addr()?,
        public: None,
        discovery: None,
    }
    .save(&viewer)?;
    let probe = crate::Probe::new(&viewer)?;
    tokio::select! {
        _ = server.accept(false) => anyhow::bail!("P abrió un escritorio"),
        result = probe.available(|_, _, _| Ok(())) => assert!(result?),
    }
    server.offer_updates(|tx, rx| {
        Box::pin(async move {
            ensure!(
                rx.read_to_end(VERSION.len()).await? == VERSION,
                "versión inválida"
            );
            tx.write_all(VERSION).await?;
            Ok(())
        })
    });
    let config = tls::client(
        &viewer.identity,
        Trust::Pinned {
            pins: vec![host.identity.fingerprint()],
            routes: true,
            fec: true,
        },
        false,
    )?;
    let mut client = crate::Pending::new(
        &mut viewer,
        Role::Viewer,
        crate::Mode::Desktop,
        server.local_addr()?,
    )?;
    client.endpoint.set_default_client_config(config);
    tokio::select! {
        _ = server.accept(false) => anyhow::bail!("U abrió un escritorio"),
        _ = tokio::time::sleep(Duration::from_secs(5)) => anyhow::bail!("consulta bloqueada"),
        result = async {
            let (mut link, _) = client.exchange(Some(b'U')).await?;
            assert!(tls::fec_negotiated(&link.conn));
            link.tx.write_all(VERSION).await?;
            link.tx.finish()?;
            assert_eq!(link.rx.read_to_end(VERSION.len()).await?, VERSION);
            Ok(())
        } => result,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_and_discovery_are_disjoint() {
    for kind in [protocol::HELLO[0], b'3', b'R', b'U', b'P'] {
        assert!(hello_allowed(false, kind));
        assert!(!hello_allowed(true, kind));
    }
    assert!(!hello_allowed(false, b'?'));
    assert!(hello_allowed(true, b'?'));
    assert!(!hello_allowed(false, 0));
    for (route, dst, physical, accepted) in [
        ("100.100.1.2 dev tailscale0", "100.100.1.1", false, true),
        ("100.100.1.2 dev eth0", "100.100.1.1", true, false),
        ("10.0.0.1 dev tailscale0", "192.168.4.27", false, false),
        ("10.0.0.1 dev tun0", "192.168.4.27", false, false),
        ("10.0.0.1 dev eth0", "100.100.1.1", true, false),
        (
            "94.26.61.21 via 192.168.4.1 dev eth0",
            "192.168.4.27",
            true,
            true,
        ),
    ] {
        let src = route.split_whitespace().next().unwrap().parse().unwrap();
        assert_eq!(
            interface(
                src,
                dst.parse().unwrap(),
                field(route, "dev").unwrap(),
                physical
            ),
            accepted
        );
    }
}
