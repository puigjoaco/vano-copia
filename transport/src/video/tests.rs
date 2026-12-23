use super::fec::Assembly;
use super::*;

fn frame(id: u32, key: bool, len: usize) -> Frame {
    Frame {
        id,
        key,
        surface: 2,
        len,
        percent: 25,
    }
}

fn data(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(31) ^ (i >> 13)) as u8)
        .collect()
}

fn assemble(frame: Frame, packets: &[Vec<u8>], lost: &[usize]) -> Result<Assembly> {
    let mut unit = Assembly::new(frame);
    for (i, packet) in packets.iter().enumerate().rev() {
        if !lost.contains(&i) {
            let (actual, index, bytes) = Frame::parse(packet)?;
            assert_eq!(actual, frame);
            assert_eq!(index, i);
            unit.insert(index, bytes);
            unit.insert(index, bytes);
        }
    }
    Ok(unit)
}

#[test]
fn every_pair_of_erasures_including_parity_and_short_tail() -> Result<()> {
    let frame = Frame {
        percent: 13,
        ..frame(23, false, 16 * 1100 - 7)
    };
    let input = data(frame.len);
    let packets = frame.packets(&input)?;
    assert_eq!(packets.len(), 18);
    for i in 0..18 {
        for j in i + 1..18 {
            assert_eq!(assemble(frame, &packets, &[i, j])?.finish()?, input);
        }
    }
    let missing = assemble(frame, &packets, &[0, 1, 2])?;
    assert!(!missing.complete());
    assert!(missing.finish().is_err());
    Ok(())
}

#[test]
fn burst_tolerance_is_per_group() -> Result<()> {
    // Tres columnas de 32+8. Una ráfaga de 24 toca 8 de cada una.
    let f = frame(1, true, 96 * 1100);
    let d = data(f.len);
    let p = f.packets(&d)?;
    assert_eq!(p.len(), 120);
    assert_eq!(assemble(f, &p, &(0..24).collect::<Vec<_>>())?.finish()?, d);
    assert!(!assemble(f, &p, &(0..27).step_by(3).collect::<Vec<_>>())?.complete());
    Ok(())
}

#[test]
fn parity_and_memory_bounds() -> Result<()> {
    for len in [
        1,
        127,
        128,
        1023,
        1024,
        1099,
        1100,
        1101,
        2047,
        2048,
        3759,
        7921,
        32 * 1100 + 1,
        65 * 1100 - 11,
        protocol::MAX_FRAME,
    ] {
        let d = data(len);
        for percent in [0, 16, 21, 24, 25] {
            let f = Frame {
                percent,
                ..frame(3, true, len)
            };
            let p = f.packets(&d)?;
            let parity = p.iter().map(|b| b.len() - fec::HEADER).sum::<usize>() - len;
            assert!(parity <= len * usize::from(percent) / 100 && parity <= 256 * 1024);
            assert!(percent < 21 || len < 128 || parity > 0);
            let lost = if parity > 0 { vec![0] } else { vec![] };
            assert_eq!(assemble(f, &p, &lost)?.finish()?, d);
        }
    }
    assert!(frame(1, true, 0).packets(&[]).is_err());
    assert!(
        frame(1, true, protocol::MAX_FRAME + 1)
            .packets(&vec![0; protocol::MAX_FRAME + 1])
            .is_err()
    );
    Ok(())
}

#[test]
fn malformed_headers_are_rejected_before_allocation() -> Result<()> {
    let mut p = frame(1, true, 777).packets(&data(777))?.remove(0);
    for i in 0..p.len() {
        assert!(Frame::parse(&p[..i]).is_err());
    }
    for index in [0, 1, 2, 3, 4, 10, 11, 14, 15] {
        let mut bad = p.clone();
        bad[index] = 255;
        assert!(Frame::parse(&bad).is_err());
    }
    for range in [4..8, 10..14] {
        let mut bad = p.clone();
        bad[range].fill(0);
        assert!(Frame::parse(&bad).is_err());
    }
    p.push(0);
    assert!(Frame::parse(&p).is_err());
    Ok(())
}

fn packet(id: u32, key: bool, surface: u16) -> Vec<u8> {
    Frame {
        surface,
        ..frame(id, key, 1)
    }
    .packets(&[id as u8])
    .unwrap()
    .remove(0)
}

fn delivered(chain: &mut Chain, now: Instant, id: u32, surface: u16) {
    assert!(
        matches!(chain.poll(now).unwrap(),Action::Deliver(f,b,_) if b == [id as u8] && f.surface==surface)
    );
}

#[test]
fn gaps_reorder_then_expire_and_require_a_new_key() -> Result<()> {
    let mut chain = Chain::default();
    let now = Instant::now();
    chain.insert(&packet(1, true, 3), now)?;
    delivered(&mut chain, now, 1, 3);
    chain.insert(&packet(3, false, 3), now)?;
    assert!(matches!(chain.poll(now)?, Action::Wait(Some(_))));
    chain.insert(&packet(2, false, 3), now)?;
    delivered(&mut chain, now, 2, 3);
    delivered(&mut chain, now, 3, 3);
    chain.insert(&packet(5, false, 3), now)?;
    let Action::Wait(Some(due)) = chain.poll(now)? else {
        panic!()
    };
    assert!(matches!(chain.poll(due)?, Action::Refresh(5)));
    for p in [packet(4, false, 3), packet(5, true, 3), packet(6, false, 3)] {
        chain.insert(&p, due)?;
        assert!(matches!(chain.poll(due)?, Action::Wait(None)));
    }
    chain.insert(&packet(7, true, 4), due)?;
    delivered(&mut chain, due, 7, 4);
    chain.insert(&packet(8, false, 3), due)?;
    assert!(matches!(chain.poll(due)?, Action::Wait(Some(_))));
    chain.insert(&packet(9, true, 5), due)?;
    delivered(&mut chain, due, 9, 5);
    Ok(())
}

#[test]
fn static_last_loss_and_missing_recovery_are_detectable() -> Result<()> {
    let mut chain = Chain::default();
    let now = Instant::now();
    chain.insert(&packet(1, true, 2), now)?;
    delivered(&mut chain, now, 1, 2);
    for (id, key) in [(2, false), (4, true)] {
        chain.announce(id, key);
        let Action::Wait(Some(due)) = chain.poll(now)? else {
            panic!()
        };
        assert!(matches!(chain.poll(due)?, Action::Refresh(n) if n==id));
        assert!(matches!(chain.poll(due)?, Action::Wait(None)));
    }
    chain.insert(&packet(5, true, 2), now)?;
    delivered(&mut chain, now, 5, 2);
    Ok(())
}

#[test]
fn new_surface_cannot_inherit_a_reordered_delta() -> Result<()> {
    let now = Instant::now();
    let mut chain = Chain::default();
    chain.insert(&packet(1, true, 2), now)?;
    delivered(&mut chain, now, 1, 2);
    chain.insert(&packet(3, false, 2), now)?;
    chain.insert(&packet(2, true, 3), now)?;
    delivered(&mut chain, now, 2, 3);
    assert!(matches!(chain.poll(now)?, Action::Wait(_)));
    Ok(())
}

#[test]
fn progress_can_overtake_the_last_datagram() -> Result<()> {
    let now = Instant::now();
    let mut chain = Chain::default();
    chain.announce(1, true);
    chain.announce(2, false);
    let Action::Wait(Some(due)) = chain.poll(now)? else {
        panic!()
    };
    let later = now + Duration::from_millis(60);
    assert!(later < due);
    chain.insert(&packet(1, true, 0), later)?;
    delivered(&mut chain, later, 1, 0);
    // La última P se perdió entera y no hay más cambios en la pantalla.
    let Action::Wait(Some(due)) = chain.poll(later)? else {
        panic!()
    };
    assert!(matches!(chain.poll(due)?, Action::Refresh(2)));
    assert!(matches!(chain.poll(due)?, Action::Wait(None)));
    Ok(())
}

#[tokio::test]
async fn stalled_consumer_skips_the_expired_chain() -> Result<()> {
    let (tx, frames) = mpsc::channel(3);
    let (expired, stale) = watch::channel(0);
    let mut video = Video {
        frames,
        switched: false,
        pump: tokio::spawn(std::future::pending()),
    };
    for id in 1..=3 {
        let age = if id == 1 { DELTA_TIME } else { Duration::ZERO };
        tx.send(Ready {
            reference: Some(Reference {
                key: if id < 3 { 1 } else { 3 },
                queued: Instant::now() - age,
                expired: expired.clone(),
            }),
            picture: (2, vec![id as u8], Duration::ZERO),
        })
        .await
        .unwrap();
    }
    assert_eq!(video.next().await?.picture.1, [3]);
    assert_eq!(*stale.borrow(), 1);
    Ok(())
}

#[test]
fn codec_backlog_expires_one_reference_even_after_transport_dequeue() {
    let (expired, mut stale) = watch::channel(0);
    let queued = |key| Ready {
        reference: Some(Reference {
            key,
            queued: Instant::now(),
            expired: expired.clone(),
        }),
        picture: (2, vec![42], Duration::ZERO),
    };
    let mut first = queued(1);
    assert!(first.fresh());
    // El códec no entregó un búfer a tiempo. Hasta la P aún joven
    // necesita la referencia descartada.
    first.reference.as_mut().unwrap().queued -= DELTA_TIME;
    assert!(!first.fresh());
    assert_eq!(*stale.borrow_and_update(), 1);
    assert!(!first.fresh());
    assert!(!queued(1).fresh());
    assert!(!stale.has_changed().unwrap());
    assert!(queued(4).fresh());
    first.reference = None;
    assert!(first.fresh());
}

#[test]
fn expired_partial_and_conflicting_metadata() -> Result<()> {
    let now = Instant::now();
    let mut chain = Chain::default();
    let p = frame(1, true, 1650).packets(&data(1650))?;
    chain.insert(&p[0], now)?;
    assert!(chain.insert(&packet(1, true, 2), now).is_err());
    for part in &p[1..] {
        chain.insert(part, now + KEY_TIME)?;
    }
    assert!(matches!(chain.poll(now + KEY_TIME)?, Action::Refresh(1)));
    Ok(())
}

#[test]
fn stronger_protection_after_loss_then_decay() {
    let mut t = Instant::now();
    let mut path = PathStats::default();
    let mut p = Protection {
        path,
        last: t,
        percent: 0,
        clean: 0,
        losses: 0,
    };
    for (lost, expected) in [(1, 21), (3, 24), (0, 24), (1, 21)] {
        t += Duration::from_millis(250);
        path.sent_packets += 100;
        path.lost_packets += lost;
        p.sample(path, t);
        assert_eq!(p.percent, expected);
    }
    for _ in 0..12 {
        t += Duration::from_millis(250);
        path.sent_packets += 100;
        p.sample(path, t);
    }
    assert_eq!(p.percent, 0);
}

async fn pair(
    server_fec: bool,
    client_fec: bool,
    routes: bool,
) -> Result<(Connection, Connection)> {
    use crate::tls::{self, Trust};
    use quinn::Endpoint;
    use session::Installation;
    let tmp = tempfile::tempdir()?;
    let host = Installation::open(&tmp.path().join("host"))?;
    let client = Installation::open(&tmp.path().join("client"))?;
    let addr = "127.0.0.1:0".parse()?;
    let mut sc = tls::server(
        &host.identity,
        Trust::Pinned {
            pins: vec![client.identity.fingerprint()],
            routes: routes || server_fec,
            fec: server_fec,
        },
        true,
    )?;
    let mut limits = crate::limits(true);
    limits.congestion_controller_factory(Arc::new(congestion::Adaptive));
    sc.transport_config(Arc::new(limits));
    let cc = tls::client(
        &client.identity,
        Trust::Pinned {
            pins: vec![host.identity.fingerprint()],
            routes: routes || client_fec,
            fec: client_fec,
        },
        true,
    )?;
    let server = Endpoint::server(sc.clone(), addr)?;
    let endpoint = Endpoint::client(addr)?;
    let dial = endpoint.connect_with(cc, server.local_addr()?, "vano.local")?;
    let (viewer, tower) = tokio::try_join!(dial, async {
        server.accept().await.unwrap().retry().unwrap();
        let incoming = server.accept().await.unwrap();
        assert!(incoming.remote_address_validated());
        incoming.accept_with(Arc::new(sc)).unwrap().await
    })?;
    Ok((viewer, tower))
}

#[tokio::test]
async fn full_queue_keeps_all_video_fragments_when_audio_arrives() -> Result<()> {
    let (viewer, tower) = pair(true, true, true).await?;
    let mut delta = frame(2, false, 7700);
    delta.percent = 0;
    let packets = delta.packets(&data(delta.len))?;
    let sound = protocol::Audio {
        surface: 2,
        index: 1,
        age_us: 0,
        payload: &[42; 160],
    }
    .encode();
    for packet in &packets {
        tower.send_datagram_wait(packet.clone().into()).await?;
    }
    assert!(tower.datagram_send_buffer_space() < sound.len());
    let audio = send_audio(&tower, sound.clone(), Duration::from_millis(180));
    tokio::pin!(audio);
    tokio::select! {
        biased;
        _ = &mut audio => panic!("el audio expulsó vídeo"),
        _ = std::future::ready(()) => (),
    }
    let sent = audio.await?;
    timeout(Duration::from_secs(2), async {
        for packet in packets {
            assert_eq!(viewer.read_datagram().await?, packet);
        }
        if sent {
            assert_eq!(viewer.read_datagram().await?, sound);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn full_output_defers_one_refresh_and_keeps_reading_audio_and_progress() -> Result<()> {
    let (viewer, tower) = pair(true, true, true).await?;
    let mut sender = Sender::open(&tower, Arc::default()).await?.unwrap();
    let (tx, rx) = viewer.accept_bi().await?;
    let (output, mut frames) = mpsc::channel(1);
    let (audio, mut sound) = mpsc::channel(1);
    let pump = tokio::spawn(receive(viewer, tx, rx, output, audio));
    timeout(Duration::from_secs(3), async {
        sender.send(&tower, 2, true, Instant::now(), &[1]).await?;
        sender.send(&tower, 2, false, Instant::now(), &[2]).await?;
        // Una segunda clave se anunció, pero no llegó ningún fragmento.
        sender.tx.write_all(&(KEY | 3).to_be_bytes()).await?;
        tower
            .send_datagram_wait(Bytes::from_static(b"audio"))
            .await?;
        assert_eq!(sound.recv().await.unwrap(), b"audio".as_slice());
        assert!(
            timeout(Duration::from_millis(250), sender.requests.next())
                .await
                .is_err()
        );
        assert_eq!(frames.recv().await.unwrap().picture.1, [1]);
        assert_eq!(sender.requests.next().await?, 3);
        assert!(
            timeout(Duration::from_millis(40), sender.requests.next())
                .await
                .is_err()
        );
        pump.abort();
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn duplicate_requests_yield_and_share_a_rate_limit() -> Result<()> {
    let (viewer, tower) = pair(true, true, true).await?;
    let refresh = Arc::<AtomicBool>::default();
    let mut sender = Sender::open(&tower, refresh.clone()).await?.unwrap();
    sender.send(&tower, 2, true, Instant::now(), &[1]).await?;
    let (mut tx, _rx) = viewer.accept_bi().await?;
    tx.write_all(&1u32.to_be_bytes().repeat(17)).await?;
    timeout(Duration::from_secs(2), async {
        sender.requested().await?;
        assert!(refresh.swap(false, Ordering::Relaxed));
        let start = Instant::now();
        for _ in 0..16 {
            sender.requested().await?;
        }
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert!(!refresh.load(Ordering::Relaxed));
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn isolated_change_during_slow_key_survives_until_encoding() -> Result<()> {
    let (viewer, tower) = pair(true, true, true).await?;
    let refresh = Arc::<AtomicBool>::default();
    let mut sender = Sender::open(&tower, refresh.clone()).await?.unwrap();
    let active = sender.datagrams.clone();
    assert!(!active.load(Ordering::Relaxed));
    let change;
    {
        // Detener el envío entre la clave pequeña y su réplica.
        let key = sender.send(&tower, 2, true, Instant::now(), &[1]);
        tokio::pin!(key);
        tokio::select! {
            biased;
            _ = &mut key => panic!("la clave no cedió entre copias"),
            _ = std::future::ready(()) => (),
        }
        assert!(active.load(Ordering::Relaxed));
        change = Instant::now();
        tokio::time::sleep(DELTA_TIME + Duration::from_millis(20)).await;
        key.await?;
    }
    sender.send(&tower, 2, false, change, &[2]).await?;
    assert_eq!(sender.id, 2);
    assert!(!refresh.load(Ordering::Relaxed));
    timeout(Duration::from_secs(2), async {
        let mut chain = Chain::default();
        let lost = viewer.read_datagram().await?;
        let replica = viewer.read_datagram().await?;
        assert_eq!(lost, replica);
        for (id, packet) in [(1, replica), (2, viewer.read_datagram().await?)] {
            let now = Instant::now();
            chain.insert(&packet, now)?;
            delivered(&mut chain, now, id, 2);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn negotiation_falls_back_in_both_directions_and_loss_requests_one_key() -> Result<()> {
    use crate::tls;
    timeout(Duration::from_secs(8), async {
        for (server_fec, client_fec, routes) in [
            (false, true, true),
            (true, false, true),
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let (viewer, tower) = pair(server_fec, client_fec, routes).await?;
            for connection in [&viewer, &tower] {
                assert_eq!(tls::wake_negotiated(connection), routes);
                assert_eq!(tls::fec_negotiated(connection), server_fec && client_fec);
            }
            let refresh = Arc::new(AtomicBool::new(false));
            let sender = Sender::open(&tower, refresh.clone()).await?;
            let (mut video, mut audio) = incoming(&viewer).await?;
            assert!(!congestion::activated(&tower));
            if !server_fec || !client_fec {
                assert!(sender.is_none() && video.is_none());
                let mut stream = tower.open_uni().await?;
                stream.write_all(b"legacy").await?;
                stream.finish()?;
                assert_eq!(next(&viewer, &mut video, false).await?.1, b"legacy");
                continue;
            }
            let mut sender = sender.unwrap();
            let mut previous = tower.open_uni().await?;
            previous.write_all(&[0, 2, 44]).await?;
            previous.finish()?;
            assert_eq!(next(&viewer, &mut video, true).await?.1, [44]);
            let mut path = sender.protection.path;
            for lost in [25, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1] {
                assert!(!refresh.load(Ordering::Relaxed));
                path.sent_packets += 100;
                path.lost_packets += lost;
                sender.protection.last -= Duration::from_millis(250);
                assert!(!sender.active(path, false));
            }
            assert!(refresh.swap(false, Ordering::Relaxed));
            // Cuando llegue la clave ya no se cumple el umbral de 3/8.
            for _ in 0..4 {
                path.sent_packets += 100;
                sender.protection.last -= Duration::from_millis(250);
                assert!(!sender.active(path, false));
            }
            assert_eq!(sender.protection.losses.count_ones(), 2);
            assert!(!refresh.load(Ordering::Relaxed));
            assert!(sender.active(path, true));
            // Una referencia sana adelanta incluso a un flujo sin FIN.
            let mut late = tower.open_uni().await?;
            late.write_all(&[0, 2, 45]).await?;
            let first = data(11_000);
            sender.send(&tower, 2, true, Instant::now(), &first).await?;
            assert_eq!(next(&viewer, &mut video, true).await?.1, first);
            assert!(congestion::activated(&tower));
            let _ = late.finish();
            // Anunciar sin entregar ningún fragmento de la segunda imagen.
            sender.id += 1;
            sender.tx.write_all(&sender.id.to_be_bytes()).await?;
            let opus = protocol::Audio {
                surface: 2,
                index: 1,
                age_us: 0,
                payload: &[42],
            }
            .encode();
            tower.send_datagram(opus.clone().into())?;
            assert_eq!(audio.next(&viewer).await?, opus);
            sender.requested().await?;
            assert!(refresh.swap(false, Ordering::Relaxed));
            sender.send(&tower, 2, false, Instant::now(), &[3]).await?;
            sender.send(&tower, 3, true, Instant::now(), &[4]).await?;
            let (surface, frame, _) = next(&viewer, &mut video, true).await?;
            assert_eq!((surface, frame), (3, vec![4]));
            assert!(!refresh.load(Ordering::Relaxed));
            sender.key_sent -= DELTA_TIME;
            sender
                .send(&tower, 3, false, Instant::now() - DELTA_TIME, &[5])
                .await?;
            assert!(refresh.load(Ordering::Relaxed));
            assert_eq!(sender.id, 3);
        }
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
