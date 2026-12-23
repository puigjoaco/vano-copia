use super::*;
use crate::pairing::tests::{address, assert_free};

#[tokio::test]
async fn mobile_is_one_way_and_only_commits_after_both_approvals() -> Result<()> {
    for action in [
        "approve", "reject", "cancel", "lost", "closed", "known", "disk",
    ] {
        let root = tempfile::tempdir()?;
        let path = root.path().join("desktop");
        let app = Installation::open_shared(&path)?;
        let mut phone = Installation::open(&root.path().join("phone"))?;
        if action == "known" {
            app.approve_named(
                Role::MobileHost,
                &phone.identity.fingerprint(),
                "Teléfono 2",
            )?;
        }
        let addr = SocketAddrV4::new(address(), 0);
        let (mut host, socket) = reserve(Installation::open_shared(&path)?, addr)?;
        let (states, mut screen) = watch::channel(State::Starting);
        let (buttons, actions) = mpsc::channel(4);
        let _open = (action != "closed").then(|| buttons.clone());
        let server = async {
            let result = host.run().await;
            host.finish(result).await;
        };
        let client = async {
            let State::Phone(target, _) =
                *screen.wait_for(|s| matches!(s, State::Phone(..))).await?
            else {
                unreachable!()
            };
            assert!(app.claim()?.is_none());
            assert!(reserve(Installation::open_shared(&path)?, addr).is_err());
            if action == "approve" {
                // La lista de otra app sondea este mismo puerto antes del móvil.
                let other = Installation::open(&root.path().join("other"))?;
                other.approve(Role::Viewer, &app.identity.fingerprint())?;
                transport::Routes {
                    lan: target.into(),
                    public: None,
                    discovery: None,
                }
                .save(&other)?;
                assert!(!matches!(
                    transport::Probe::new(&other)?
                        .available(|_, _, _| Ok(()))
                        .await,
                    Ok(true)
                ));
            }
            let remote = Pending::new(&mut phone, Role::Viewer, Mode::MobilePair, target.into())?;
            let result = remote
                .pair_named("Casa", |code| async move {
                    assert_ne!(action, "known");
                    let current = screen
                        .wait_for(|s| matches!(s, State::Code { .. }))
                        .await?
                        .clone();
                    assert!(
                        matches!(current, State::Code { code: displayed, .. } if displayed == code)
                    );
                    match action {
                        "lost" => return Ok(false),
                        "closed" => drop(buttons),
                        "reject" => buttons.send(Action::Reject).await.unwrap(),
                        _ => {
                            if action == "disk" {
                                std::fs::create_dir(path.join("mobile"))?;
                            }
                            buttons.send(Action::Confirm(code)).await.unwrap();
                            let _ = screen.wait_for(|s| *s == State::Waiting).await?;
                            if action == "cancel" {
                                buttons.send(Action::Cancel).await.unwrap();
                            } else {
                                return Ok(true);
                            }
                        }
                    }
                    std::future::pending().await
                })
                .await;
            assert_eq!(result.is_ok(), action == "approve");
            Ok::<_, anyhow::Error>(())
        };
        let ((), result, remote) = timeout(Duration::from_secs(8), async {
            tokio::join!(server, receive(socket, &states, actions), client)
        })
        .await
        .context(action)?;
        remote?;
        assert_free(&app);
        assert!(app.peers(Role::Viewer)?.is_empty());
        assert!(app.peers(Role::Host)?.is_empty());
        if action == "approve" {
            assert_eq!(result?.host, "S26 Ultra");
            assert_eq!(phone.peer(Role::Viewer)?, Some(app.identity.fingerprint()));
            assert_eq!(
                app.peer(Role::MobileHost)?,
                Some(phone.identity.fingerprint())
            );
        } else if action == "known" {
            assert_eq!(
                result.unwrap_err().downcast::<Error>()?,
                Error::KnownPhone("Teléfono 2".into())
            );
            assert_eq!(app.devices()?.len(), 1);
        } else {
            assert!(result.is_err());
            if action == "disk" {
                assert!(matches!(
                    result.unwrap_err().downcast::<Error>()?,
                    Error::Partial(_)
                ));
                std::fs::remove_dir(root.path().join("desktop/mobile"))?;
            } else if action == "lost" {
                assert_eq!(result.unwrap_err().downcast::<Error>()?, Error::Interrupted);
            }
            assert!(app.devices()?.is_empty());
            assert!(phone.peers(Role::Viewer)?.is_empty());
        }
    }
    Ok(())
}

#[tokio::test]
async fn mobile_bind_retries_share_the_reservation_deadline() -> Result<()> {
    for when in ["before", "during", "retry"] {
        let root = tempfile::tempdir()?;
        let path = root.path().join("desktop");
        let app = Installation::open_shared(&path)?;
        let busy = std::net::UdpSocket::bind((address(), 0))?;
        let std::net::SocketAddr::V4(addr) = busy.local_addr()? else {
            unreachable!()
        };
        let before = boottime();
        let (mut host, socket) = reserve(Installation::open_shared(&path)?, addr)?;
        let limit = Duration::from_secs(120);
        assert!((before + limit..=boottime() + limit).contains(&host.deadline));
        let expired = when != "retry";
        if expired {
            host.deadline = boottime() + Duration::from_millis(50);
        }
        if when == "before" {
            sleep(Duration::from_millis(70)).await;
        }
        let server = async {
            let result = host.run().await;
            host.finish(result).await;
        };
        let (states, mut screen) = watch::channel(State::Starting);
        let (buttons, actions) = mpsc::channel(1);
        let client = async {
            if !expired {
                sleep(Duration::from_millis(1300)).await;
                drop(busy);
                screen.changed().await.unwrap();
                assert!(matches!(*screen.borrow(), State::Phone(..)));
                buttons.send(Action::Cancel).await.unwrap();
            }
        };
        let ((), result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(server, receive(socket, &states, actions), client)
        })
        .await?;
        assert_eq!(
            result.unwrap_err().downcast::<Error>()?,
            if expired {
                Error::Expired
            } else {
                Error::Cancelled
            }
        );
        assert_free(&app);
    }
    Ok(())
}
