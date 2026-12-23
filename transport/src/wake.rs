//! El paquete mágico sale solo por petición local. Ni la ruta de
//! descubrimiento ni los reintentos de QUIC vuelven a enviarlo.
use super::{Link, Route, Routes, routes::route_socket};
use anyhow::{Context, Result, ensure};
use session::{AccessError, Installation};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::Duration,
};
use tokio::time::{sleep, timeout};

const PORT: u16 = 48372;
const BURSTS: usize = 4;

pub(super) fn remember(app: &Installation, lan: SocketAddr, info: &[u8]) -> Result<()> {
    let IpAddr::V4(ip) = lan.ip() else {
        return Ok(());
    };
    let mut data = [0; 14];
    data[..4].copy_from_slice(&ip.octets());
    data[4..].copy_from_slice(info);
    app.save_wake_data(&data)
}

struct Target {
    lan: SocketAddr,
    public: Option<Ipv4Addr>,
    broadcast: Ipv4Addr,
    mac: [u8; 6],
}

impl Target {
    fn load(app: &Installation) -> Option<Self> {
        let routes = Routes::load(app).ok()??;
        let data: [u8; 14] = app.wake_data().ok()??.try_into().ok()?;
        let lan = Ipv4Addr::from(<[u8; 4]>::try_from(&data[..4]).ok()?);
        let mac: [u8; 6] = data[4..10].try_into().ok()?;
        let broadcast = Ipv4Addr::from(<[u8; 4]>::try_from(&data[10..]).ok()?);
        // Una ruta cambiada o un complemento truncado no autoriza un envío.
        // Admitir únicamente una difusión posible de esa LAN privada.
        if routes.lan.ip() != lan
            || !lan.is_private()
            || !broadcast.is_private()
            || mac == [0; 6]
            || mac[0] & 1 != 0
            || lan == broadcast
            || !(2..=24).any(|bits| lan.to_bits() | ((1 << bits) - 1) == broadcast.to_bits())
        {
            return None;
        }
        Some(Self {
            lan: routes.lan,
            public: routes.public,
            broadcast,
            mac,
        })
    }

    fn packet(&self) -> [u8; 102] {
        let mut packet = [0xff; 102];
        for chunk in packet[6..].as_chunks_mut::<6>().0 {
            chunk.copy_from_slice(&self.mac);
        }
        packet
    }

    fn destinations(&self) -> [Option<SocketAddr>; 4] {
        [
            self.public.map(|ip| SocketAddr::from((ip, PORT))),
            Some(SocketAddr::new(self.lan.ip(), PORT)),
            Some(SocketAddr::from((self.broadcast, 9))),
            Some(SocketAddr::from((Ipv4Addr::BROADCAST, 9))),
        ]
    }

    async fn send(&self, bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>) -> Result<()> {
        let destinations = self.destinations();
        let outside =
            destinations[0].and_then(|addr| route_socket(addr, Route::Public, &bind).ok());
        // Las dos difusiones usan el mismo socket que la LAN verificada.
        let local = route_socket(self.lan, Route::Lan, bind).ok();
        burst(
            &self.packet(),
            destinations,
            outside.as_ref(),
            local.as_ref(),
        )
        .await
    }
}

async fn burst(
    packet: &[u8; 102],
    destinations: [Option<SocketAddr>; 4],
    outside: Option<&UdpSocket>,
    local: Option<&UdpSocket>,
) -> Result<()> {
    let broadcast = local.filter(|udp| udp.set_broadcast(true).is_ok());
    let sockets = [outside, local, broadcast, broadcast];
    let mut sent = false;
    for i in 0..BURSTS {
        if i != 0 {
            sleep(Duration::from_secs(1)).await;
        }
        for (udp, addr) in sockets.into_iter().zip(destinations) {
            if let (Some(udp), Some(addr)) = (udp, addr) {
                sent |= udp.send_to(packet, addr).is_ok();
            }
        }
    }
    ensure!(sent, AccessError::NoRoute);
    Ok(())
}

pub fn available(app: &Installation) -> bool {
    Target::load(app).is_some()
}

pub async fn connect(
    app: &Installation,
    bind: impl Fn(&UdpSocket, SocketAddr, Route) -> Result<()>,
) -> Result<Link<'_>> {
    let target = Target::load(app).context(AccessError::MissingWake)?;
    target.send(&bind).await?;
    timeout(Duration::from_secs(90), async {
        loop {
            match super::connect(app, target.lan, false, &bind).await {
                Err(e) if AccessError::of(&e) == Some(AccessError::NoRoute) => {
                    sleep(Duration::from_secs(1)).await
                }
                result => return result,
            }
        }
    })
    .await
    .context(AccessError::NoRoute)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use session::{Role::Viewer, fingerprint};

    const INFO: [u8; 10] = [2, 1, 2, 3, 4, 5, 192, 168, 7, 255];

    #[test]
    fn saved_target_requires_matching_pin_lan_and_unicast_mac() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut app = Installation::open(&tmp.path().join("viewer"))?;
        let mut routes = Routes {
            lan: "192.168.4.27:1234".parse()?,
            public: Some("94.26.61.21".parse()?),
            discovery: Some("100.100.1.1".parse()?),
        };
        assert!(remember(&app, routes.lan, &INFO).is_err());
        app.approve(Viewer, &fingerprint(b"tower"))?;
        routes.save(&app)?;
        assert!(!available(&app));
        for bad in [
            [0; 10],
            [255; 10],
            [1, 1, 2, 3, 4, 5, 192, 168, 7, 255],
            [2, 1, 2, 3, 4, 5, 10, 0, 0, 255],
        ] {
            remember(&app, routes.lan, &bad)?;
            assert!(!available(&app));
        }
        remember(&app, routes.lan, &INFO)?;
        assert_eq!(app.route_data()?.unwrap().len(), 18);
        let target = Target::load(&app).unwrap();
        assert_eq!(
            target.destinations(),
            [
                Some("94.26.61.21:48372".parse()?),
                Some("192.168.4.27:48372".parse()?),
                Some("192.168.7.255:9".parse()?),
                Some("255.255.255.255:9".parse()?),
            ]
        );
        app.approve_named(Viewer, &fingerprint(b"book"), "Book")?;
        app.select_viewer(Some("Book"))?;
        routes.save(&app)?;
        assert!(!available(&app));
        app.select_viewer(None)?;
        assert!(available(&app));
        routes.lan = "192.168.4.28:48372".parse()?;
        routes.save(&app)?;
        assert!(!available(&app));
        app.revoke_named(Viewer, "Torre")?;
        assert!(!tmp.path().join("viewer/routes.wake").exists());
        Ok(())
    }

    #[tokio::test]
    async fn loopback_captures_only_four_standard_packets_per_destination() -> Result<()> {
        let target = Target {
            lan: "192.168.4.27:48372".parse()?,
            public: None,
            broadcast: "192.168.7.255".parse()?,
            mac: INFO[..6].try_into()?,
        };
        let packet = target.packet();
        assert_eq!(&packet[..6], &[0xff; 6]);
        assert_eq!(packet[6..], INFO[..6].repeat(16));
        let listen = || UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
        let (outside, local) = (listen()?, listen()?);
        let receivers = [listen()?, listen()?, listen()?, listen()?];
        let destinations = receivers
            .each_ref()
            .map(|udp| Some(udp.local_addr().unwrap()));
        burst(&packet, destinations, Some(&outside), Some(&local)).await?;
        for (i, udp) in receivers.iter().enumerate() {
            udp.set_nonblocking(true)?;
            let mut data = [0; 103];
            for _ in 0..4 {
                let (n, src) = udp.recv_from(&mut data)?;
                assert_eq!(
                    src,
                    if i == 0 {
                        outside.local_addr()?
                    } else {
                        local.local_addr()?
                    }
                );
                assert_eq!(data[..n], packet);
            }
            assert_eq!(
                udp.recv(&mut data).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
        Ok(())
    }
}
