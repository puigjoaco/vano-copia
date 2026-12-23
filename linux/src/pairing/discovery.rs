//! Avahi conserva los anuncios y resolutores solo mientras viva esta
//! conexión dedicada, incluso si la terminal o el proceso desaparecen.
use super::{Device, Port};
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    time::Duration,
};
use transport::pairing::PORT;
use zbus::{MatchRule, MessageStream, Proxy, message::Type, zvariant::OwnedObjectPath};

const AVAHI: &str = "org.freedesktop.Avahi";
const SERVICE: &str = "_vano-pair._udp";
const IPV4: i32 = 0;
const LIMIT: usize = 64;
const PREFIX: usize = 12;
type Item = (i32, i32, String, String, String, u32);
type Found = (
    i32,
    i32,
    String,
    String,
    String,
    String,
    i32,
    String,
    u16,
    Vec<Vec<u8>>,
    u32,
);

pub(super) fn route(ports: &[Port], ip: Ipv4Addr, interface: Option<i32>) -> Option<&Port> {
    if ports.iter().any(|p| p.ip() == ip) {
        return None;
    }
    ports
        .iter()
        .find(|p| interface.is_none_or(|i| i == p.interface()) && p.reaches(ip))
}

fn hint(instance: &str) -> Option<&str> {
    let id = instance.strip_prefix("vano-")?;
    (id.len() == PREFIX
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    .then_some(id)
}

fn candidate(found: Found, ports: &[Port]) -> Option<Device> {
    let (interface, protocol, instance, kind, domain, _, family, address, port, txt, _) = found;
    let id = hint(&instance)?;
    let field = |key: &[u8]| {
        let mut values = txt.iter().filter_map(|v| v.strip_prefix(key));
        let value = std::str::from_utf8(values.next()?).ok()?;
        values.next().is_none().then_some(value)
    };
    let name = field(b"name=")?;
    let ip = address.parse().ok()?;
    if port != PORT
        || protocol != IPV4
        || family != IPV4
        || kind != SERVICE
        || domain != "local"
        || field(b"v=")? != "3"
        || field(b"id=")? != id
        || !session::valid_computer_name(name)
    {
        return None;
    }
    route(ports, ip, Some(interface))?;
    Some(Device {
        name: name.into(),
        ip,
        hint: id.into(),
        interface,
    })
}

pub(super) struct Discovery {
    server: Proxy<'static>,
    group: Proxy<'static>,
    signals: MessageStream,
    check: tokio::time::Interval,
    resolvers: BTreeMap<(i32, String), (Proxy<'static>, Option<Device>)>,
    overflow: bool,
    announced: bool,
}

impl Discovery {
    pub async fn open(ports: &[Port], name: &str, pin: &str) -> Result<Self> {
        let bus = zbus::connection::Builder::system()?
            .method_timeout(Duration::from_secs(2))
            .build()
            .await?;
        let owner = zbus::fdo::DBusProxy::new(&bus)
            .await?
            .get_name_owner(AVAHI.try_into()?)
            .await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(owner.as_str())?
            .build();
        let signals = MessageStream::for_match_rule(rule, &bus, Some(512)).await?;
        let server = Proxy::new(&bus, AVAHI, "/", "org.freedesktop.Avahi.Server2").await?;
        let path: OwnedObjectPath = server.call("EntryGroupNew", &()).await?;
        let group = Proxy::new(&bus, AVAHI, path, "org.freedesktop.Avahi.EntryGroup").await?;
        let id = &pin[..PREFIX];
        let instance = format!("vano-{id}");
        let txt = [
            b"v=3".to_vec(),
            format!("name={name}").into_bytes(),
            format!("id={id}").into_bytes(),
        ];
        for index in ports.iter().map(Port::interface).collect::<BTreeSet<_>>() {
            ensure!(index > 0, "interfaz de red inválida");
            let record = (
                index,
                IPV4,
                0u32,
                &instance,
                SERVICE,
                "local",
                "",
                PORT,
                &txt[..],
            );
            group.call::<_, _, ()>("AddService", &record).await?;
            let args = (index, IPV4, SERVICE, "local", 0u32);
            let path: OwnedObjectPath = server.call("ServiceBrowserPrepare", &args).await?;
            let browser =
                Proxy::new(&bus, AVAHI, path, "org.freedesktop.Avahi.ServiceBrowser").await?;
            browser.call::<_, _, ()>("Start", &()).await?;
        }
        group.call::<_, _, ()>("Commit", &()).await?;
        // Un método aceptado aún puede acabar en conflicto o sin servicio.
        loop {
            match group.call::<_, _, i32>("GetState", &()).await? {
                0 | 1 => tokio::time::sleep(Duration::from_millis(80)).await,
                2 => break,
                _ => anyhow::bail!("Avahi no pudo publicar el equipo"),
            }
        }
        let mut discovery = Self {
            server,
            group,
            signals,
            check: tokio::time::interval(Duration::from_secs(2)),
            resolvers: BTreeMap::new(),
            overflow: false,
            announced: false,
        };
        // Un daemon con IPv4 desactivada o sin ninguna de las interfaces
        // solicitadas puede aceptar el grupo pero no publicar en la LAN.
        while !discovery.announced {
            discovery.next(ports, pin).await?;
        }
        Ok(discovery)
    }

    pub fn list(&self) -> (Vec<Device>, bool) {
        listing(
            self.resolvers
                .values()
                .filter_map(|(_, device)| device.as_ref()),
            self.overflow,
        )
    }

    // false pide volver a explorar si quedaron instancias sin resolver.
    pub async fn next(&mut self, ports: &[Port], own: &str) -> Result<bool> {
        let message = tokio::select! {
            msg = self.signals.next() => msg.context("se cerró el bus de Avahi")??,
            _ = self.check.tick() => {
                ensure!(self.group.call::<_, _, i32>("GetState", &()).await? == 2, "anuncio retirado");
                return Ok(true);
            }
        };
        let header = message.header();
        let path = header.path().context("señal sin ruta")?;
        match header.member().map(|m| m.as_str()) {
            Some(op @ ("ItemNew" | "ItemRemove")) => {
                let (index, proto, name, kind, domain, _): Item = message.body().deserialize()?;
                if proto != IPV4
                    || kind != SERVICE
                    || domain != "local"
                    || !ports.iter().any(|p| p.interface() == index)
                    || hint(&name).is_none()
                {
                    return Ok(true);
                }
                if hint(&name) == Some(&own[..PREFIX]) {
                    self.announced |= op == "ItemNew";
                    return Ok(true);
                }
                let key = (index, name);
                if op == "ItemRemove" {
                    if let Some((resolver, _)) = self.resolvers.remove(&key) {
                        resolver.call::<_, _, ()>("Free", &()).await?;
                        return Ok(!self.overflow);
                    }
                } else if !self.resolvers.contains_key(&key) {
                    if self.resolvers.len() >= LIMIT * 2 {
                        self.overflow = true;
                        return Ok(true);
                    }
                    let args = (index, IPV4, &key.1, SERVICE, "local", IPV4, 0u32);
                    let path: OwnedObjectPath =
                        self.server.call("ServiceResolverPrepare", &args).await?;
                    let resolver = Proxy::new(
                        self.server.connection(),
                        AVAHI,
                        path,
                        "org.freedesktop.Avahi.ServiceResolver",
                    )
                    .await?;
                    resolver.call::<_, _, ()>("Start", &()).await?;
                    self.resolvers.insert(key, (resolver, None));
                }
            }
            Some("Found") => {
                let found: Found = message.body().deserialize()?;
                if let Some(((index, name), (_, device))) = self
                    .resolvers
                    .iter_mut()
                    .find(|(_, (r, _))| r.path() == path)
                {
                    // Una actualización inválida también reemplaza la anterior.
                    *device = candidate(found, ports)
                        .filter(|d| d.interface == *index && hint(name) == Some(&d.hint));
                }
            }
            Some("Failure") => {
                if let Some((_, device)) =
                    self.resolvers.values_mut().find(|(r, _)| r.path() == path)
                {
                    *device = None;
                } else if header
                    .interface()
                    .is_some_and(|i| i.as_str() == "org.freedesktop.Avahi.ServiceBrowser")
                {
                    anyhow::bail!("falló la búsqueda de Avahi");
                }
            }
            _ => (),
        }
        Ok(true)
    }
}

fn listing<'a>(devices: impl Iterator<Item = &'a Device>, overflow: bool) -> (Vec<Device>, bool) {
    let distinct: BTreeSet<_> = devices.collect();
    let saturated = overflow || distinct.len() > LIMIT;
    (
        distinct.into_iter().take(LIMIT).cloned().collect(),
        saturated,
    )
}

#[test]
fn duplicates_share_a_slot_and_an_overflowing_device_reappears_when_one_leaves() {
    let entries: Vec<_> = (0..=LIMIT)
        .map(|i| Device {
            name: format!("Equipo {i:02}"),
            hint: format!("{i:012x}"),
            interface: 7,
            ip: Ipv4Addr::new(192, 168, 1, i as u8 + 1),
        })
        .collect();
    let expected = |devices: &[Device], saturated| (devices.to_vec(), saturated);
    let duplicates = std::iter::repeat_n(&entries[0], LIMIT);
    assert_eq!(
        listing(duplicates.chain(&entries[1..2]), false),
        expected(&entries[..2], false)
    );
    assert_eq!(
        listing(entries.iter(), false),
        expected(&entries[..LIMIT], true)
    );
    assert_eq!(
        listing(entries.iter().skip(1), false),
        expected(&entries[1..], false)
    );
    assert_eq!(
        listing(entries.iter().take(1), true),
        expected(&entries[..1], true)
    );
}
