//! Alta recíproca entre computadores. Esta escucha nunca habla escritorio,
//! alta manual por huellas ni alta del teléfono.
use super::{Channels, Trust, authenticated, physical, same_subnet, socket, tls};
use anyhow::{Context, Result, ensure};
use quinn::{Connecting, Connection, ConnectionError, Endpoint, Runtime};
use session::{Identity, Role, valid_computer_name};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddrV4},
    sync::Arc,
};

pub const PORT: u16 = 48373;
pub const REJECTED: u32 = 11;

pub struct Port {
    endpoint: Endpoint,
    socket: Arc<dyn quinn::AsyncUdpSocket>,
    lan: Lan,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Lan {
    index: i32,
    name: String,
    ip: Ipv4Addr,
    mask: u32,
}

impl Lan {
    fn all() -> Result<Vec<Self>> {
        let mut lans = Vec::new();
        let interfaces = if_addrs::get_if_addrs()?;
        for interface in &interfaces {
            if let if_addrs::IfAddr::V4(v4) = &interface.addr
                && let Some(index) = interface.index.and_then(|i| i32::try_from(i).ok())
                && index > 0
                && v4.ip.is_private()
                && physical(&interface.name)
                && interface.is_oper_up()
                && interface.name != "tailscale0"
                && !interfaces
                    .iter()
                    .any(|other| other.name != interface.name && other.ip() == v4.ip)
            {
                lans.push(Self {
                    index,
                    name: interface.name.clone(),
                    ip: v4.ip,
                    mask: v4.netmask.to_bits(),
                });
            }
        }
        lans.sort();
        Ok(lans)
    }
}

/// Direcciones de la LAN física que se pueden ofrecer al teléfono.
pub fn addresses() -> Result<Vec<Ipv4Addr>> {
    Ok(Lan::all()?.into_iter().map(|lan| lan.ip).collect())
}

impl Port {
    pub fn listen(id: &Identity) -> Result<Vec<Self>> {
        Lan::all()?
            .into_iter()
            .map(|lan| Self::open(id, lan))
            .collect()
    }

    pub fn current(ports: &[Self]) -> Result<bool> {
        Ok(ports.iter().map(|p| &p.lan).eq(&Lan::all()?))
    }

    pub fn loopback(id: &Identity, ip: Ipv4Addr) -> Result<Self> {
        ensure!(ip.is_loopback(), "se requiere loopback");
        Self::open(
            id,
            Lan {
                index: 0,
                name: String::new(),
                ip,
                mask: 0xff000000,
            },
        )
    }

    fn open(id: &Identity, lan: Lan) -> Result<Self> {
        let (udp, mask) = socket(SocketAddrV4::new(lan.ip, PORT).into(), Role::Host)?;
        if lan.index != 0 {
            let name = socket2::SockRef::from(&udp).device()?;
            ensure!(
                mask == lan.mask && name.as_deref() == Some(lan.name.as_bytes()),
                "cambió la interfaz LAN"
            );
        }
        let runtime = Arc::new(quinn::TokioRuntime);
        let socket = runtime.wrap_udp_socket(udp)?;
        let mut endpoint = Endpoint::new_with_abstract_socket(
            Default::default(),
            Some(tls::server(id, Trust::ComputerPair, false)?),
            socket.clone(),
            runtime,
        )?;
        endpoint.set_default_client_config(tls::client(id, Trust::ComputerPair, false)?);
        Ok(Self {
            endpoint,
            socket,
            lan,
        })
    }

    pub fn ip(&self) -> Ipv4Addr {
        self.lan.ip
    }

    pub fn interface(&self) -> i32 {
        self.lan.index
    }

    pub fn reaches(&self, ip: Ipv4Addr) -> bool {
        let host = ip.to_bits() & !self.lan.mask;
        (ip.is_private() || (self.ip().is_loopback() && ip.is_loopback()))
            && same_subnet(self.ip(), ip, self.lan.mask)
            && host != 0
            && host != !self.lan.mask
    }

    pub fn connect(&self, addr: SocketAddrV4) -> Result<Connecting> {
        ensure!(self.reaches(*addr.ip()), "dirección fuera de la LAN");
        Ok(self.endpoint.connect(addr.into(), "vano.local")?)
    }

    pub async fn accept(&self) -> Result<Connecting> {
        loop {
            let request = self.endpoint.accept().await.context("escucha cerrada")?;
            if !matches!(request.remote_address().ip(), IpAddr::V4(ip) if self.reaches(ip)) {
                request.ignore();
                continue;
            }
            if !request.remote_address_validated() {
                request.retry()?;
                continue;
            }
            return Ok(request.accept()?);
        }
    }

    pub fn stop(&self) {
        self.endpoint.set_server_config(None);
    }

    pub async fn drain(self) {
        self.endpoint.close(0u32.into(), b"fin");
        self.endpoint.wait_idle().await;
        drop(self.endpoint);
        // wait_idle solo espera a las conexiones. También el controlador
        // del endpoint posee el socket hasta terminar su última vuelta.
        while Arc::strong_count(&self.socket) != 1 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
}

pub struct Exchange {
    link: Channels,
    server: bool,
    pub pin: String,
    pub name: String,
    pub code: String,
}

impl Exchange {
    pub async fn begin(
        conn: Connection,
        server: bool,
        id: &Identity,
        name: &str,
        before_reveal: impl FnOnce(),
    ) -> Result<Self> {
        ensure!(valid_computer_name(name), "nombre local inválido");
        let own = id.fingerprint();
        let pin = authenticated(&conn, own.clone())?;
        let (tx, rx) = if server {
            conn.accept_bi().await?
        } else {
            conn.open_bi().await?
        };
        let mut link = Channels { conn, tx, rx };
        link.tx.write_all(&[name.len() as u8]).await?;
        link.tx.write_all(name.as_bytes()).await?;
        let mut len = [0];
        link.rx.read_exact(&mut len).await?;
        ensure!((1..=48).contains(&len[0]), "longitud de nombre inválida");
        let mut bytes = vec![0; len[0] as usize];
        link.rx.read_exact(&mut bytes).await?;
        let remote = String::from_utf8(bytes)?;
        ensure!(valid_computer_name(&remote), "nombre de equipo inválido");
        // Huella de longitud fija + nombre con prefijo de longitud. Siempre
        // primero quien recibió la solicitud, después quien la inició.
        let mut sides = [(&own, name), (&pin, remote.as_str())];
        if !server {
            sides.reverse();
        }
        let mut context = Vec::new();
        for (key, label) in sides {
            context.extend(key.as_bytes());
            context.push(label.len() as u8);
            context.extend(label.as_bytes());
        }
        let code = link
            .compare_bound(
                server,
                b"EXPORTER-Vano-Computer-SAS-3",
                &context,
                before_reveal,
            )
            .await?;
        Ok(Self {
            link,
            server,
            pin,
            name: remote,
            code,
        })
    }

    async fn exchange(&mut self, byte: u8) -> Result<()> {
        self.link.tx.write_all(&[byte]).await?;
        let mut answer = [0];
        self.link.rx.read_exact(&mut answer).await?;
        ensure!(answer == [byte], "respuesta de alta inesperada");
        Ok(())
    }

    pub async fn confirm(&mut self) -> Result<()> {
        self.exchange(b'Y').await
    }

    pub async fn commit(&mut self) -> Result<()> {
        // Ninguno escribe mientras el otro siga esperando la decisión local.
        self.exchange(b'C').await
    }

    pub async fn saved(mut self) -> Result<()> {
        self.exchange(b'S').await?;
        // El cierre QUIC puede adelantarse a datos fiables aún en vuelo.
        if self.server {
            let mut ack = [0];
            self.link.rx.read_exact(&mut ack).await?;
            ensure!(&ack == b"A", "falta confirmar el guardado");
            self.link.conn.close(2u32.into(), b"alta");
        } else {
            self.link.tx.write_all(b"A").await?;
            ensure!(
                matches!(self.link.conn.closed().await, ConnectionError::ApplicationClosed(end)
                    if end.error_code == 2u32.into() && end.reason.as_ref() == b"alta"),
                "el otro equipo no confirmó el guardado"
            );
        }
        Ok(())
    }
}
