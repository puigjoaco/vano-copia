//! El visor mantiene la ventana y su destino durante un corte de red.
use anyhow::Result;
use futures_util::StreamExt;
use std::{net::SocketAddr, time::Duration};
use tokio::time::sleep;
use zbus::{Connection, Proxy};

#[derive(Clone, Copy)]
pub enum Change {
    Resume,
    Network,
}

impl Change {
    fn ready(self, message: &zbus::Message) -> bool {
        match self {
            Self::Resume => matches!(message.body().deserialize::<bool>(), Ok(false)),
            // NM_STATE_CONNECTED_LOCAL, SITE o GLOBAL. Para LAN basta LOCAL.
            Self::Network => matches!(message.body().deserialize::<u32>(), Ok(50 | 60 | 70)),
        }
    }

    async fn listen(self) -> Result<()> {
        let bus = Connection::system().await?;
        let (name, path, interface, signal) = match self {
            Self::Resume => (
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
                "PrepareForSleep",
            ),
            Self::Network => (
                "org.freedesktop.NetworkManager",
                "/org/freedesktop/NetworkManager",
                "org.freedesktop.NetworkManager",
                "StateChanged",
            ),
        };
        let proxy = Proxy::new(&bus, name, path, interface).await?;
        let mut events = proxy.receive_signal(signal).await?;
        while let Some(event) = events.next().await {
            if self.ready(&event) {
                return Ok(());
            }
        }
        anyhow::bail!("bus del sistema cerrado")
    }

    pub async fn wait(self) {
        if self.listen().await.is_err() {
            // Sin bus quedan el plazo de QUIC y los reintentos por reloj.
            std::future::pending::<()>().await;
        }
    }
}

const FIRST: Duration = Duration::from_millis(350);

fn longer(delay: Duration) -> Duration {
    (delay * 2).min(Duration::from_secs(15))
}

pub async fn connect(app: &session::Installation, lan: SocketAddr) -> Result<transport::Link<'_>> {
    retry(
        || transport::connect(app, lan, true, |_, _, _| Ok(())),
        || async {
            tokio::select! {
                _ = Change::Resume.wait() => (),
                _ = Change::Network.wait() => (),
            }
        },
    )
    .await
}

async fn retry<T, D: Future<Output = Result<T>>, F: Future<Output = ()>>(
    mut dial: impl FnMut() -> D,
    change: impl Fn() -> F,
) -> Result<T> {
    let mut delay = FIRST;
    let event = change();
    tokio::pin!(event);
    loop {
        match dial().await {
            Err(e) if matches!(e.to_string().as_str(), "sin ruta" | "VPN") => (),
            other => return other,
        }
        tokio::select! {
            _ = sleep(delay) => delay = longer(delay),
            _ = &mut event => {
                event.set(change());
                delay = FIRST;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    #[test]
    fn solo_al_despertar_o_recuperar_conectividad() -> Result<()> {
        for (sleeping, expected) in [(true, false), (false, true)] {
            let message = zbus::Message::signal("/test", "app.vano.Test", "PrepareForSleep")?
                .build(&sleeping)?;
            assert_eq!(Change::Resume.ready(&message), expected);
        }
        for state in [20u32, 30, 40, 50, 60, 70] {
            let message =
                zbus::Message::signal("/test", "app.vano.Test", "StateChanged")?.build(&state)?;
            assert_eq!(Change::Network.ready(&message), state >= 50);
        }
        assert_eq!(
            (0..20).fold(FIRST, |d, _| longer(d)),
            Duration::from_secs(15)
        );
        Ok(())
    }

    #[tokio::test]
    async fn la_red_despierta_el_reintento_y_cerrar_lo_cancela() {
        let attempts = Cell::new(0);
        let change = tokio::sync::Notify::new();
        let dial = || {
            attempts.set(attempts.get() + 1);
            let error = if attempts.get() == 2 {
                "VPN"
            } else {
                "sin ruta"
            };
            ready(Err::<(), _>(anyhow::anyhow!(error)))
        };
        {
            let attempt = retry(dial, || change.notified());
            tokio::pin!(attempt);
            for i in 1..=3 {
                tokio::select! {
                    biased;
                    _ = &mut attempt => panic!("dejó de reintentar"),
                    _ = ready(()) => assert_eq!(attempts.get(), i),
                }
                change.notify_one();
            }
        }
        tokio::task::yield_now().await;
        assert_eq!(attempts.get(), 3);
        for error in ["sesión terminada", "acceso revocado", "equipo ocupado"] {
            let result = retry(|| ready(Err::<(), _>(anyhow::anyhow!(error))), || ready(())).await;
            assert_eq!(result.unwrap_err().to_string(), error);
        }
    }
}
